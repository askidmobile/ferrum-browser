//! Only overlap in-flight system lookups. Completed addresses and negative
//! responses are never cached here. The operating system owns DNS and TTL.
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Condvar, Mutex, OnceLock, Weak, mpsc},
    time::{Duration, Instant},
};

type Answer = Result<Vec<SocketAddr>, String>;
type Task = Box<dyn FnOnce() + Send>;
type Queries = Arc<Mutex<HashMap<String, Weak<Query>>>>;
const QUEUE_LIMIT: usize = 128;
pub(crate) const CANCEL_CHECK: Duration = Duration::from_millis(20);
/// Only outstanding requests with a lifetime token need a periodic wake
/// while the remote server has stopped sending. Other reads stay blocking.
pub(crate) const RESPONSE_CANCEL_CHECK: Duration = Duration::from_millis(100);

/// Keep blocking OS calls off the HTTP workers. A timed out or abandoned
/// caller must be able to return even when it initiated the lookup.
fn pool() -> &'static mpsc::SyncSender<Task> {
    static POOL: OnceLock<mpsc::SyncSender<Task>> = OnceLock::new();
    POOL.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Task>(QUEUE_LIMIT);
        let rx = Arc::new(Mutex::new(rx));
        for i in 0..8 {
            let worker = rx.clone();
            if std::thread::Builder::new()
                .name(format!("ferrum-dns-{i}"))
                .spawn(move || {
                    loop {
                        let next = worker.lock().unwrap_or_else(|e| e.into_inner()).recv();
                        let Ok(task) = next else { break };
                        task();
                    }
                })
                .is_err()
            {
                break;
            }
        }
        tx
    })
}

#[derive(Default)]
struct Query {
    answer: Mutex<Option<Answer>>,
    ready: Condvar,
}

impl Query {
    fn finish(active: &Queries, key: &str, subscribers: &Weak<Query>, answer: Answer) {
        // Remove before waking anyone. A later request must consult the OS
        // even when it arrives while a previous subscriber is returning.
        {
            let mut table = active.lock().unwrap_or_else(|p| p.into_inner());
            if table.get(key).is_some_and(|q| q.ptr_eq(subscribers)) {
                table.remove(key);
            }
        }
        if let Some(query) = subscribers.upgrade() {
            *query.answer.lock().unwrap_or_else(|p| p.into_inner()) = Some(answer);
            query.ready.notify_all();
        }
    }

    fn wait(&self, start: Instant, timeout: Duration, cancelled: impl Fn() -> bool) -> Answer {
        let mut answer = self.answer.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if cancelled() {
                return Err("DNS lookup cancelled".into());
            }
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return Err("DNS lookup timed out".into());
            }
            if let Some(result) = &*answer {
                return result.clone();
            }
            answer = self
                .ready
                .wait_timeout(answer, remaining.min(CANCEL_CHECK))
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }
}

#[derive(Clone, Default)]
pub struct Resolver {
    active: Queries,
    pub(crate) document: Option<Weak<()>>,
    request: Option<Weak<()>>,
}

impl crate::HttpClient {
    /// Attach the caller's existing cancellation token to this client
    /// clone. Tokens never cross IPC or become part of a shared query.
    pub fn with_request_lifetime(mut self, alive: Weak<()>) -> Self {
        self.resolver.request = Some(alive);
        self
    }

    pub(crate) fn request_lifetime(&self, req: &crate::HttpRequest) -> Option<&Weak<()>> {
        if req.keepalive {
            None
        } else {
            self.resolver
                .request
                .as_ref()
                .or(self.resolver.document.as_ref())
        }
    }

    pub(crate) fn request_cancelled(&self, req: &crate::HttpRequest) -> bool {
        !req.keepalive
            && [
                self.resolver.document.as_ref(),
                self.resolver.request.as_ref(),
            ]
            .into_iter()
            .flatten()
            .any(|life| life.strong_count() == 0)
    }
}

impl Resolver {
    pub(crate) fn resolve(
        &self,
        key: &str,
        host: &str,
        port: u16,
        timeout: Duration,
        clock: &crate::timing::Clock,
        cancelled: impl Fn() -> bool,
    ) -> Answer {
        if cancelled() {
            return Err("DNS lookup cancelled".into());
        }
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(vec![SocketAddr::new(ip, port)]);
        }
        clock.stamp(|t, at| t.dns_start = Some(at));
        let host = host.to_owned();
        let result = self.query(key, timeout, cancelled, move || {
            let mut addrs = Vec::new();
            for addr in (host.as_str(), port)
                .to_socket_addrs()
                .map_err(|e| format!("DNS resolution failed for '{host}': {e}"))?
                .take(32)
            {
                // Preserve system preference, including IPv6 scope IDs.
                if !addrs.contains(&addr) {
                    addrs.push(addr);
                }
            }
            if addrs.is_empty() {
                Err(format!("DNS resolution failed for '{host}': no addresses"))
            } else {
                Ok(addrs)
            }
        });
        clock.stamp(|t, at| t.dns_end = Some(at));
        result
    }

    fn query(
        &self,
        key: &str,
        timeout: Duration,
        cancelled: impl Fn() -> bool,
        lookup: impl FnOnce() -> Answer + Send + 'static,
    ) -> Answer {
        let start = Instant::now();
        if timeout.is_zero() {
            return Err("DNS lookup timed out".into());
        }
        let mut table = self.active.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(query) = table.get(key).and_then(Weak::upgrade) {
            drop(table);
            return query.wait(start, timeout, cancelled);
        }
        let query = Arc::new(Query::default());
        let subscribers = Arc::downgrade(&query);
        table.insert(key.to_owned(), subscribers.clone());
        drop(table);
        let active = self.active.clone();
        let owner = key.to_owned();
        let waiters = subscribers.clone();
        let task = Box::new(move || {
            // If every caller has gone away, skip a queued lookup. A running
            // getaddrinfo may finish normally, with no one retaining its result.
            let result = if waiters.strong_count() == 0 {
                Err("DNS lookup cancelled".into())
            } else {
                catch_unwind(AssertUnwindSafe(lookup))
                    .unwrap_or_else(|_| Err("DNS lookup failed".into()))
            };
            Query::finish(&active, &owner, &waiters, result);
        });
        if pool().try_send(task).is_err() {
            Query::finish(
                &self.active,
                key,
                &subscribers,
                Err("DNS queue unavailable".into()),
            );
        }
        query.wait(start, timeout, cancelled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HttpClient, HttpRequest, Url};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    const WAIT: Duration = Duration::from_secs(5);
    fn answer(port: u16) -> Answer {
        Ok(vec![SocketAddr::from(([127, 0, 0, 1], port))])
    }
    fn wait_for(resolver: &Resolver, key: &str, count: usize) {
        let until = Instant::now() + WAIT;
        loop {
            let n = resolver
                .active
                .lock()
                .unwrap()
                .get(key)
                .map_or(0, Weak::strong_count);
            if n == count {
                return;
            }
            assert!(
                Instant::now() < until,
                "expected {count} subscribers, found {n}"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn eight_subscribers_one_lookup_and_no_positive_or_negative_ttl() {
        let resolver = Resolver::default();
        let invocations = Arc::new(AtomicUsize::new(0));
        let (release, gate) = mpsc::channel();
        let owner = resolver.clone();
        let hits = invocations.clone();
        let first = thread::spawn(move || {
            owner.query(
                "example",
                WAIT,
                || false,
                move || {
                    hits.fetch_add(1, Ordering::Relaxed);
                    gate.recv_timeout(WAIT).unwrap();
                    answer(443)
                },
            )
        });
        wait_for(&resolver, "example", 1);
        let others = (0..7)
            .map(|_| {
                let client = resolver.clone();
                let hits = invocations.clone();
                thread::spawn(move || {
                    client.query(
                        "example",
                        WAIT,
                        || false,
                        move || {
                            hits.fetch_add(1, Ordering::Relaxed);
                            answer(0)
                        },
                    )
                })
            })
            .collect::<Vec<_>>();
        wait_for(&resolver, "example", 8);
        release.send(()).unwrap();
        assert_eq!(first.join().unwrap(), answer(443));
        for other in others {
            assert_eq!(other.join().unwrap(), answer(443));
        }
        assert_eq!(invocations.load(Ordering::Relaxed), 1);
        assert!(resolver.active.lock().unwrap().is_empty());
        assert_eq!(
            resolver.query("example", WAIT, || false, || Err("temporary".into())),
            Err("temporary".into())
        );
        assert_eq!(
            resolver.query("example", WAIT, || false, || answer(8443)),
            answer(8443)
        );
    }

    #[test]
    fn cancelled_initiator_and_expired_waiter_leave_other_subscribers_running() {
        let alive = Arc::new(());
        let client = HttpClient::new().with_request_lifetime(Arc::downgrade(&alive));
        let first = client.clone();
        let mut req = HttpRequest::get(Url::parse("https://example.test/").unwrap());
        let original = req.clone();
        let (release, gate) = mpsc::channel();
        let (started, ready) = mpsc::channel();
        let owner = thread::spawn(move || {
            first.resolver.query(
                "example",
                WAIT,
                || first.request_cancelled(&original),
                move || {
                    started.send(()).unwrap();
                    gate.recv_timeout(WAIT).unwrap();
                    answer(443)
                },
            )
        });
        ready.recv_timeout(WAIT).unwrap();
        let second = client.resolver.clone();
        let survivor = thread::spawn(move || second.query("example", WAIT, || false, || answer(0)));
        wait_for(&client.resolver, "example", 2);
        drop(alive);
        assert!(owner.join().unwrap().unwrap_err().contains("cancelled"));
        req.keepalive = true;
        assert!(!client.request_cancelled(&req));
        let timed =
            client
                .resolver
                .query("example", Duration::from_millis(10), || false, || answer(0));
        assert!(timed.unwrap_err().contains("timed out"));
        release.send(()).unwrap();
        assert_eq!(survivor.join().unwrap(), answer(443));
    }

    #[test]
    fn active_lookups_are_partitioned_by_top_level_site_authority_and_port() {
        let client = HttpClient::new();
        let key = |name: &str, page: &str| {
            client.connection_key(&HttpRequest::subresource_get(
                Url::parse(name).unwrap(),
                &Url::parse(page).unwrap(),
            ))
        };
        let site = "https://one.test/";
        let base = key("https://cdn.test/a", site);
        assert_eq!(base, key("https://cdn.test/b", site));
        let (release, gate) = mpsc::channel();
        let resolver = client.resolver.clone();
        let first_key = base.clone();
        let first = thread::spawn(move || {
            resolver.query(
                &first_key,
                WAIT,
                || false,
                move || {
                    gate.recv_timeout(WAIT).unwrap();
                    answer(443)
                },
            )
        });
        wait_for(&client.resolver, &base, 1);
        for other in [
            key("https://cdn.test/a", "https://two.test/"),
            key("https://cdn.test:8443/a", site),
            key("https://other.test/a", site),
        ] {
            assert_ne!(base, other);
            assert_eq!(
                client
                    .resolver
                    .query(&other, WAIT, || false, || answer(444)),
                answer(444)
            );
        }
        release.send(()).unwrap();
        assert_eq!(first.join().unwrap(), answer(443));
    }
}
