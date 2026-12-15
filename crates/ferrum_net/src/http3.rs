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
    HttpClient, HttpRequest, HttpResponse, HttpVersion, Url,
    http1::{Fields, Head},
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

const MAX_PEERS: usize = 16;
const MAX_ROUTES: usize = 256;
const QUEUE: usize = 48;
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
struct Peer {
    queue: mpsc::SyncSender<Job>,
    open: Arc<AtomicBool>,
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
    pub(crate) fn observe(&self, url: &Url, fields: &Fields) {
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
        let site = url.origin();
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
        let origin = req.url.origin();
        let (tx, rx) = crate::progress::multiplex::channel(req);
        let now = Instant::now();
        let connect = client.connect_timeout.min(if forced {
            Duration::from_secs(8)
        } else {
            Duration::from_millis(1400)
        });
        let deadline = now + connect + client.read_timeout;
        {
            let mut s = self.state.lock().map_err(|_| "HTTP/3 pool unavailable")?;
            s.cooling.retain(|_, until| *until > now);
            if !forced
                && (s.cooling.contains_key(&origin)
                    || !s.routes.get(&origin).is_some_and(|until| *until > now))
            {
                return Ok(None);
            }
            s.peers.retain(|_, p| p.open.load(Ordering::Acquire));
            let job = Job {
                fields: crate::http2::fields(client, req)?,
                payload: req.body.clone().unwrap_or_default(),
                method: req.method.clone(),
                tx,
                deadline,
            };
            if let Some(peer) = s.peers.get(&origin) {
                if peer.queue.try_send(job).is_err() {
                    return if forced {
                        Err("HTTP/3 worker busy".into())
                    } else {
                        Ok(None)
                    };
                }
            } else {
                if s.peers.len() >= MAX_PEERS {
                    return if forced {
                        Err("HTTP/3 connection limit".into())
                    } else {
                        Ok(None)
                    };
                }
                let (queue, jobs) = mpsc::sync_channel(QUEUE);
                queue
                    .try_send(job)
                    .map_err(|_| "HTTP/3 queue unavailable")?;
                let open = Arc::new(AtomicBool::new(true));
                let live = open.clone();
                let mut url = req.url.clone();
                url.path = "/".into();
                url.query = None;
                url.fragment = None;
                std::thread::Builder::new()
                    .name("ferrum-h3".into())
                    .stack_size(2 * 1024 * 1024)
                    .spawn(move || {
                        let until = now + connect;
                        let result =
                            connection::Connection::connect(&url, url.effective_port(), until)
                                .and_then(|mut conn| {
                                    conn.initialize(until)?;
                                    Ok(conn)
                                });
                        match result {
                            Ok(conn) => session::drive(conn, jobs, live),
                            Err(e) => {
                                live.store(false, Ordering::Release);
                                for job in jobs.try_iter() {
                                    job.tx.send(Reply::NotSent(e.clone()));
                                }
                            }
                        }
                    })
                    .map_err(|e| e.to_string())?;
                s.opened += 1;
                s.peers.insert(origin.clone(), Peer { queue, open });
            }
        }
        let (reply, sent) = rx.wait(
            client,
            req,
            None,
            start,
            deadline,
            "HTTP/3 response unavailable",
        )?;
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
