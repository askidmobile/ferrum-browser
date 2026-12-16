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
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

const MAX_POOLED: usize = 24;
const MAX_WAITING: usize = 64;
const MAX_ACTIVE: usize = 32;

#[derive(Default, Clone)]
pub struct Http2Pool {
    sessions: Arc<Mutex<HashMap<String, Handle>>>,
    connecting: Flights,
}

#[derive(Clone)]
struct Handle {
    jobs: mpsc::SyncSender<Job>,
    open: Arc<AtomicBool>,
    used: Instant,
    tls: Option<String>,
}

pub(crate) enum Negotiated {
    Http1(Stream),
    Http2(HttpResponse),
}

enum Failure {
    NotSent(String),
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
    fn lookup(&self, key: &str) -> Result<Option<Handle>, String> {
        let mut pool = self.sessions.lock().map_err(|_| "HTTP/2 pool closed")?;
        let Some(h) = pool.get_mut(key).filter(|h| h.open.load(Ordering::Acquire)) else {
            return Ok(None);
        };
        h.used = Instant::now();
        Ok(Some(h.clone()))
    }

    fn install(&self, key: &str, stream: Stream, timeout: Duration) -> Result<Handle, String> {
        let mut pool = self.sessions.lock().map_err(|_| "HTTP/2 pool closed")?;
        pool.retain(|_, h| h.open.load(Ordering::Acquire));
        // A slow handshake may have outlived the bounded wait below.
        if let Some(h) = pool.get_mut(key) {
            h.used = Instant::now();
            return Ok(h.clone());
        }
        if pool.len() >= MAX_POOLED
            && let Some(old) = pool
                .iter()
                .min_by_key(|(_, h)| h.used)
                .map(|(k, _)| k.clone())
        {
            pool.remove(&old);
        }
        let (jobs, rx) = mpsc::sync_channel(MAX_WAITING);
        let open = Arc::new(AtomicBool::new(true));
        let handle = Handle {
            jobs,
            open: open.clone(),
            tls: stream.summary(),
            used: Instant::now(),
        };
        std::thread::Builder::new()
            .name("ferrum-h2".into())
            .spawn(move || session::drive(stream, rx, open, timeout))
            .map_err(|e| e.to_string())?;
        pool.insert(key.to_owned(), handle.clone());
        Ok(handle)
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
            let handle = if let Some(h) = self.lookup(&key)? {
                h
            } else {
                let delay = client.connect_timeout.min(Duration::from_millis(1400));
                let _opening = self.connecting.enter(&key, delay, || client.request_cancelled(req));
                if client.request_cancelled(req) {
                    return Err("Request cancelled".into());
                }
                if let Some(h) = self.lookup(&key)? {
                    h
                } else {
                    let stream = client.open_stream(req, true)?;
                    // Plain HTTP/2 is only reached with explicit prior knowledge.
                    if let Stream::Secure(tls) = &stream
                        && tls.negotiated_protocol() != b"h2"
                    {
                        return Ok(Negotiated::Http1(stream));
                    }
                    retry = false;
                    self.install(&key, stream, client.read_timeout)?
                }
            };
            if client.request_cancelled(req) {
                return Err("Request cancelled".into());
            }
            match handle.send(client, req, start) {
                Ok(response) => return Ok(Negotiated::Http2(response)),
                Err(Failure::NotSent(_)) if retry => {
                    // The idle worker died with this job still in its queue.
                    // Never retry a stream which might have been written.
                    retry = false;
                    handle.open.store(false, Ordering::Release);
                }
                Err(Failure::Failed(e) | Failure::NotSent(e)) => return Err(e),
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
            Ok(()) => {}
            Err(mpsc::TrySendError::Disconnected(_)) => {
                return Err(Failure::NotSent("HTTP/2 connection closed".into()));
            }
            Err(mpsc::TrySendError::Full(_)) => {
                return Err(Failure::Failed("HTTP/2 connection saturated".into()));
            }
        }
        // Stream idle timeouts are enforced by the worker. Bound the total
        // lifetime as well even if a peer sends just enough data to keep going.
        let (result, sent) = rx
            .wait(
                client,
                req,
                self.tls.as_deref(),
                start,
                Instant::now() + timeout.saturating_mul(8),
                "HTTP/2 connection ended before response",
            )
            .map_err(Failure::Failed)?;
        let (head, bytes) = result?;
        client
            .finish_multiplexed(req, head, bytes, self.tls.clone(), start, sent)
            .map_err(Failure::Failed)
    }
}
