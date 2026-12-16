//! HTTP/3 client pool. Upgrade only an authenticated same-host, same-port
//! HTTPS origin which explicitly advertised h3. Routes live in memory.
mod connection;
mod crypto;
mod framing;
mod qpack;
mod recovery;
mod session;
mod streams;
mod table;
mod wire;

use crate::{
    HttpClient, HttpRequest, HttpResponse, HttpVersion,
    http1::{Fields, Head},
};
use std::{
    collections::HashMap,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

const MAX_PEERS: usize = 16;
const MAX_ROUTES: usize = 256;
const QUEUE: usize = 48;
// Alt-Svc is a hint. An existing TCP path should remain usable on networks
// that silently drop UDP. This is a single budget per peer, not per request.
const UPGRADE_DELAY: Duration = Duration::from_millis(300);

struct Setup {
    fallback_at: Instant,
    result: Mutex<Option<Result<(), String>>>,
    ready: Condvar,
}
impl Setup {
    fn new(start: Instant) -> Self {
        Self {
            fallback_at: start + UPGRADE_DELAY,
            result: Mutex::new(None),
            ready: Condvar::new(),
        }
    }
    fn finish(&self, result: Result<(), String>) {
        *self.result.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
        self.ready.notify_all();
    }
    fn wait(&self, forced: bool, deadline: Instant, cancelled: impl Fn() -> bool) -> Result<bool, String> {
        let until = if forced {
            deadline
        } else {
            self.fallback_at.min(deadline)
        };
        let mut state = self.result.lock().map_err(|_| "HTTP/3 setup failed")?;
        while state.is_none() && !cancelled() {
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() { break; }
            state = self.ready.wait_timeout(state, remaining.min(crate::resolver::CANCEL_CHECK))
                .map_err(|_| "HTTP/3 setup failed")?.0;
        }
        if cancelled() {
            return Err("Request cancelled".into());
        }
        match state.as_ref() {
            Some(Ok(())) => Ok(true),
            _ if !forced => Ok(false),
            Some(Err(e)) => Err(e.clone()),
            None => Err("HTTP/3 setup timed out".into()),
        }
    }
}

enum Reply {
    Complete(Head, Vec<u8>, usize),
    NotSent(String),
    Failed(String),
}
struct Job {
    fields: Fields,
    method: String,
    payload: Vec<u8>,
    deadline: Instant,
    tx: crate::progress::multiplex::Sender<Reply>,
}
#[derive(Clone)]
struct Peer {
    queue: mpsc::SyncSender<Job>,
    open: Arc<AtomicBool>,
    setup: Arc<Setup>,
}
#[derive(Default)]
struct State {
    routes: HashMap<String, Instant>,
    cooling: HashMap<String, Instant>,
    peers: HashMap<String, Peer>,
    opened: u64,
}
#[derive(Clone, Default)]
pub struct Http3Pool {
    state: Arc<Mutex<State>>,
}

fn advertised(value: &str, port: u16) -> Option<Duration> {
    if value.trim().eq_ignore_ascii_case("clear") {
        return Some(Duration::ZERO);
    }
    for alternative in value.split(',') {
        let mut parts = alternative.split(';');
        let Some((name, authority)) = parts.next()?.trim().split_once('=') else {
            continue;
        };
        if name.trim() != "h3" || authority.trim() != format!("\":{port}\"") {
            continue;
        }
        let mut ttl = 86400;
        let mut found = false;
        for p in parts {
            let Some((key, val)) = p.trim().split_once('=') else {
                continue;
            };
            if key.trim().eq_ignore_ascii_case("ma") {
                if found {
                    return None;
                }
                found = true;
                ttl = val.trim().parse::<u64>().ok()?.min(86400);
            }
        }
        return Some(Duration::from_secs(ttl));
    }
    None
}
impl Http3Pool {
    pub(crate) fn observe(&self, client: &HttpClient, req: &HttpRequest, fields: &Fields) {
        let url = &req.url;
        if !url.is_https() {
            return;
        }
        let Some(lifetime) = fields
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("alt-svc"))
            .find_map(|(_, v)| advertised(v, url.effective_port()))
        else {
            return;
        };
        let Ok(mut s) = self.state.lock() else {
            return;
        };
        let site = client.connection_key(req);
        if lifetime.is_zero() {
            s.routes.remove(&site);
            if let Some(peer) = s.peers.remove(&site) {
                peer.open.store(false, Ordering::Release);
            }
            return;
        }
        let now = Instant::now();
        s.routes.retain(|_, until| *until > now);
        if s.routes.len() < MAX_ROUTES || s.routes.contains_key(&site) {
            s.routes.insert(site, now + lifetime);
        }
    }
    pub fn connections_opened(&self) -> u64 {
        self.state.lock().map_or(0, |g| g.opened)
    }
    pub fn clear(&self) {
        if let Ok(mut s) = self.state.lock() {
            for peer in s.peers.values() {
                peer.open.store(false, Ordering::Release);
            }
            s.peers.clear();
            s.routes.clear();
            s.cooling.clear();
        }
    }
    pub(crate) fn exchange(
        &self,
        client: &HttpClient,
        req: &HttpRequest,
        start: Instant,
    ) -> Result<Option<HttpResponse>, String> {
        let forced = client.force_version == Some(HttpVersion::Http3);
        if !req.url.is_https() {
            return if forced {
                Err("HTTP/3 requires HTTPS".into())
            } else {
                Ok(None)
            };
        }
        let origin = client.connection_key(req);
        let now = Instant::now();
        let connect = client.connect_timeout.min(if forced {
            Duration::from_secs(8)
        } else {
            Duration::from_millis(1400)
        });
        let deadline = now + connect + client.read_timeout;
        let mut probe = None;
        let peer = {
            let mut s = self.state.lock().map_err(|_| "HTTP/3 pool unavailable")?;
            s.cooling.retain(|_, until| *until > now);
            if !forced
                && (s.cooling.contains_key(&origin)
                    || !s.routes.get(&origin).is_some_and(|until| *until > now))
            {
                return Ok(None);
            }
            s.peers.retain(|_, p| p.open.load(Ordering::Acquire));
            if let Some(peer) = s.peers.get(&origin) {
                peer.clone()
            } else {
                if s.peers.len() >= MAX_PEERS {
                    return if forced {
                        Err("HTTP/3 connection limit".into())
                    } else {
                        Ok(None)
                    };
                }
                let (queue, jobs) = mpsc::sync_channel(QUEUE);
                let peer = Peer {
                    queue,
                    open: Arc::new(AtomicBool::new(true)),
                    setup: Arc::new(Setup::new(now)),
                };
                let live = peer.open.clone();
                let setup = peer.setup.clone();
                let pool = Arc::downgrade(&self.state);
                let route = origin.clone();
                let resolver = client.resolver.clone();
                let mut url = req.url.clone();
                url.path = "/".into();
                url.query = None;
                url.fragment = None;
                // A tentative QUIC handshake may continue after fallback.
                // Keep it separate until we know this request used it.
                let clock = crate::timing::Clock::new(start, 0., 0, false);
                probe = Some(clock.clone());
                std::thread::Builder::new()
                    .name("ferrum-h3".into())
                    .stack_size(2 * 1024 * 1024)
                    .spawn(move || {
                        let until = now + connect;
                        let result =
                            connection::Connection::connect(&url, url.effective_port(), until, &clock,
                                &resolver, &route, || !live.load(Ordering::Acquire))
                                .and_then(|mut conn| {
                                    conn.initialize(until)?;
                                    Ok(conn)
                                });
                        match result {
                            Ok(conn) => {
                                setup.finish(Ok(()));
                                if live.load(Ordering::Acquire) {
                                    session::drive(conn, jobs, live);
                                }
                            }
                            Err(e) => {
                                // All callers may have already fallen back to
                                // TCP. Remember this failure even in that case.
                                if let Some(pool) = pool.upgrade()
                                    && let Ok(mut state) = pool.lock()
                                    && state
                                        .peers
                                        .get(&route)
                                        .is_some_and(|p| Arc::ptr_eq(&p.open, &live))
                                {
                                    state
                                        .cooling
                                        .insert(route, Instant::now() + Duration::from_secs(300));
                                }
                                live.store(false, Ordering::Release);
                                setup.finish(Err(e));
                            }
                        }
                    })
                    .map_err(|e| e.to_string())?;
                s.opened += 1;
                s.peers.insert(origin.clone(), peer.clone());
                peer
            }
        };
        // Never enqueue the actual request before setup completes. A slow
        // QUIC negotiation can continue warming the connection, but cannot
        // replay a request that has already fallen back to HTTP/2 or HTTP/1.
        if !peer.setup.wait(forced, now + connect, || client.request_cancelled(req))? {
            return Ok(None);
        }
        let (tx, rx) = crate::progress::multiplex::channel(req);
        let job = Job {
            fields: crate::http2::fields(client, req)?,
            payload: req.body.clone().unwrap_or_default(),
            method: req.method.clone(),
            tx,
            deadline,
        };
        if !peer.open.load(Ordering::Acquire) || peer.queue.try_send(job).is_err() {
            return if forced {
                Err("HTTP/3 worker unavailable".into())
            } else {
                Ok(None)
            };
        }
        let (reply, sent) = rx.wait(
            client,
            req,
            None,
            start,
            deadline,
            "HTTP/3 response unavailable",
        )?;
        if matches!(&reply, Reply::Complete(..)) && let Some(clock) = probe {
            let sample = clock.finish();
            req.clock.stamp(|t, _| {
                t.dns_start = sample.dns_start;
                t.dns_end = sample.dns_end;
                t.connect_start = sample.connect_start;
                t.secure_start = sample.secure_start;
                t.connect_end = sample.connect_end;
            });
        }
        match reply {
            Reply::Complete(head, raw, bits) => client
                .finish_multiplexed(
                    req,
                    head,
                    raw,
                    Some(format!("TLS 1.3 ({bits}-bit)")),
                    start,
                    sent,
                )
                .map(Some),
            Reply::NotSent(e) => {
                if forced {
                    return Err(e);
                }
                if let Ok(mut s) = self.state.lock() {
                    s.cooling
                        .insert(origin, Instant::now() + Duration::from_secs(300));
                }
                Ok(None)
            }
            Reply::Failed(e) => Err(e),
        }
    }
}

#[test]
fn alt_svc_never_changes_server_address() {
    assert_eq!(
        advertised("h3=\":443\"; ma=60", 443),
        Some(Duration::from_secs(60))
    );
    assert_eq!(
        advertised("h2=\":443\", h3=\":443\"; ma=0", 443),
        Some(Duration::ZERO)
    );
    assert_eq!(advertised("clear", 443), Some(Duration::ZERO));
    for v in [
        "h3=\"elsewhere:443\"",
        "h3=\":1234\"",
        "h3-29=\":443\"",
        "h3=\":443\";ma=1;ma=2",
    ] {
        assert_eq!(advertised(v, 443), None);
    }
}

#[test]
fn slow_upgrade_never_queues_the_request_and_a_ready_peer_is_partitioned() {
    let client = HttpClient::new();
    let url = crate::Url::parse("https://cdn.example.test/path").unwrap();
    let mut req = HttpRequest::post(url.clone(), "text/plain", b"once".to_vec());
    req.is_top_level_nav = false;
    req.initiator_url = Some(crate::Url::parse("https://site.test/").unwrap());
    let pool = &client.http3;
    pool.observe(
        &client,
        &req,
        &vec![("Alt-Svc".into(), "h3=\":443\"".into())],
    );
    let setup = Arc::new(Setup::new(Instant::now() - UPGRADE_DELAY));
    let (queue, rx) = mpsc::sync_channel(1);
    pool.state.lock().unwrap().peers.insert(
        client.connection_key(&req),
        Peer {
            queue,
            open: Arc::new(AtomicBool::new(true)),
            setup: setup.clone(),
        },
    );
    assert!(
        pool.exchange(&client, &req, Instant::now())
            .unwrap()
            .is_none()
    );
    assert!(
        rx.try_recv().is_err(),
        "a fallback must not leave a queued POST"
    );

    setup.finish(Ok(()));
    let mut other = req.clone();
    other.initiator_url = Some(crate::Url::parse("https://other.test/").unwrap());
    assert!(
        pool.exchange(&client, &other, Instant::now())
            .unwrap()
            .is_none()
    );
    assert!(
        rx.try_recv().is_err(),
        "another partition used the first peer"
    );
    let responder = std::thread::spawn(move || {
        let job = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(job.payload, b"once");
        job.tx
            .send(Reply::Failed("connection lost after sending".into()));
    });
    assert_eq!(
        pool.exchange(&client, &req, Instant::now()).unwrap_err(),
        "connection lost after sending"
    );
    responder.join().unwrap();
}
