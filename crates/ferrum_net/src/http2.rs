//! HTTP/2 client (RFC 9113).
pub(crate) mod hpack;
mod session;
pub(crate) use session::validate_fields;
mod tables;
use crate::{
    HttpClient, HttpRequest, HttpResponse,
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
pub struct Http2Pool(Arc<Mutex<HashMap<String, Handle>>>);

#[derive(Clone)]
struct Handle {
    jobs: mpsc::SyncSender<Job>,
    open: Arc<AtomicBool>,
    used: Instant,
    tls: Option<String>,
}

type Reply = Result<(Head, Vec<u8>), String>;
struct Job {
    method: String,
    headers: Vec<u8>,
    payload: Vec<u8>,
    deadline: Instant,
    tx: crate::progress::multiplex::Sender<Reply>,
}
impl Job {
    fn fail(self, why: &str) {
        self.tx.send(Err(why.to_string()));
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
    /// One connection per origin. Different authorities never share the TLS
    /// context, even if they resolve to the same address. No request is retried
    /// once its stream may have been written to the network.
    pub(crate) fn exchange(
        &self,
        client: &HttpClient,
        req: &HttpRequest,
        start: Instant,
        stream: Option<Stream>,
    ) -> Result<Option<HttpResponse>, String> {
        let key = req.url.origin();
        let has_new = stream.is_some();
        let handle = {
            let mut pool = self.0.lock().map_err(|_| "HTTP/2 pool closed")?;
            pool.retain(|_, h| h.open.load(Ordering::Acquire));
            if let Some(h) = pool.get_mut(&key) {
                h.used = Instant::now();
                h.clone()
            } else if let Some(stream) = stream {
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
                let timeout = client.read_timeout;
                std::thread::Builder::new()
                    .name("ferrum-h2".into())
                    .spawn(move || session::drive(stream, rx, open, timeout))
                    .map_err(|e| e.to_string())?;
                pool.insert(key, handle.clone());
                handle
            } else {
                return Ok(None);
            }
        };
        let headers = hpack::encode(&fields(client, req)?)?;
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
        match handle.jobs.try_send(job) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Disconnected(_)) if !has_new => return Ok(None),
            Err(_) => return Err("HTTP/2 connection unavailable or saturated".into()),
        }
        // Stream idle timeouts are enforced by the worker. Bound the total
        // lifetime as well even if a peer sends just enough data to keep going.
        let (result, sent) = rx.wait(
            client,
            req,
            handle.tls.as_deref(),
            start,
            Instant::now() + timeout.saturating_mul(8),
            "HTTP/2 connection ended before response",
        )?;
        let (head, bytes) = result?;
        client
            .finish_multiplexed(req, head, bytes, handle.tls, start, sent)
            .map(Some)
    }
}
