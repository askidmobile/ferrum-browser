//! Coalesces concurrent in-flight system DNS lookups and maintains a bounded,
//! top-level-site-partitioned in-process TTL cache so repeat connections avoid
//! redundant OS `ToSocketAddrs` calls.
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
const POSITIVE_TTL: Duration = Duration::from_secs(60);
const NEGATIVE_TTL: Duration = Duration::from_secs(3);
const MAX_CACHE_ENTRIES: usize = 512;
pub(crate) const CANCEL_CHECK: Duration = Duration::from_millis(20);
/// Only outstanding requests with a lifetime token need a periodic wake
/// while the remote server has stopped sending. Other reads stay blocking.
pub(crate) const RESPONSE_CANCEL_CHECK: Duration = Duration::from_millis(100);

struct CacheEntry {
    answer: Answer,
    expires: Instant,
    used: u64,
}

#[derive(Default)]
struct DnsCache {
    entries: HashMap<String, CacheEntry>,
    seq: u64,
}

impl DnsCache {
    fn get(&mut self, key: &str, now: Instant) -> Option<Answer> {
        let next_seq = self.seq + 1;
        if let Some(entry) = self.entries.get_mut(key) {
            if now < entry.expires {
                entry.used = next_seq;
                let answer = entry.answer.clone();
                self.seq = next_seq;
                return Some(answer);
            }
            self.entries.remove(key);
        }
        None
    }

    fn put(&mut self, key: String, answer: Answer, ttl: Duration, now: Instant) {
        if ttl.is_zero() {
            return;
        }
        if !self.entries.contains_key(&key) && self.entries.len() >= MAX_CACHE_ENTRIES {
            // Evict expired entries first, then LRU.
            self.entries.retain(|_, e| now < e.expires);
            if self.entries.len() >= MAX_CACHE_ENTRIES
                && let Some(victim) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, e)| e.used)
                    .map(|(k, _)| k.clone())
            {
                self.entries.remove(&victim);
            }
        }
        self.seq += 1;
        let used = self.seq;
        self.entries.insert(
            key,
            CacheEntry {
                answer,
                expires: now + ttl,
                used,
            },
        );
    }

    fn invalidate(&mut self, key: &str) {
        self.entries.remove(key);
    }
}

fn cacheable_negative(err: &str) -> bool {
    !matches!(
        err,
        "DNS lookup cancelled"
            | "DNS lookup timed out"
            | "DNS queue unavailable"
            | "DNS lookup failed"
    )
}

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
    fn finish(
        active: &Queries,
        cache: &Arc<Mutex<DnsCache>>,
        positive_ttl: Duration,
        negative_ttl: Duration,
        key: &str,
        subscribers: &Weak<Query>,
        answer: Answer,
    ) {
        let ttl = match &answer {
            Ok(_) => positive_ttl,
            Err(err) if cacheable_negative(err) => negative_ttl,
            Err(_) => Duration::ZERO,
        };
        // Validate ownership and publish to the TTL cache while still holding
        // `active` so a timed-out or invalidated lookup can never overwrite a
        // newer resolution for the same key.
        {
            let mut table = active.lock().unwrap_or_else(|p| p.into_inner());
            if table.get(key).is_some_and(|q| q.ptr_eq(subscribers)) {
                table.remove(key);
                if !ttl.is_zero() && subscribers.strong_count() > 0 {
                    let mut guard = cache.lock().unwrap_or_else(|p| p.into_inner());
                    guard.put(key.to_owned(), answer.clone(), ttl, Instant::now());
                }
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

#[derive(Clone)]
pub struct Resolver {
    active: Queries,
    cache: Arc<Mutex<DnsCache>>,
    positive_ttl: Duration,
    negative_ttl: Duration,
    pub(crate) document: Option<Weak<()>>,
    request: Option<Weak<()>>,
}

impl Default for Resolver {
    fn default() -> Self {
        Self {
            active: Queries::default(),
            cache: Arc::new(Mutex::new(DnsCache::default())),
            positive_ttl: POSITIVE_TTL,
            negative_ttl: NEGATIVE_TTL,
            document: None,
            request: None,
        }
    }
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
    #[cfg(test)]
    pub(crate) fn seed_for_test(&self, key: &str, addrs: Vec<SocketAddr>) {
        self.cache.lock().unwrap_or_else(|p| p.into_inner()).put(
            key.to_owned(),
            Ok(addrs),
            Duration::from_secs(60),
            Instant::now(),
        );
    }

    pub(crate) fn invalidate(&self, key: &str) {
        let mut table = self.active.lock().unwrap_or_else(|p| p.into_inner());
        table.remove(key);
        self.cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .invalidate(key);
    }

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
        if let Some(cached) = self
            .cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(key, start)
        {
            return cached;
        }
        let mut table = self.active.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(query) = table.get(key).and_then(Weak::upgrade) {
            drop(table);
            return query.wait(start, timeout, cancelled);
        }
        if let Some(cached) = self
            .cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(key, Instant::now())
        {
            return cached;
        }
        let query = Arc::new(Query::default());
        let subscribers = Arc::downgrade(&query);
        table.insert(key.to_owned(), subscribers.clone());
        drop(table);
        let active = self.active.clone();
        let cache = self.cache.clone();
        let positive_ttl = self.positive_ttl;
        let negative_ttl = self.negative_ttl;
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
            Query::finish(
                &active,
                &cache,
                positive_ttl,
                negative_ttl,
                &owner,
                &waiters,
                result,
            );
        });
        if pool().try_send(task).is_err() {
            Query::finish(
                &self.active,
                &self.cache,
                self.positive_ttl,
                self.negative_ttl,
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
    fn eight_subscribers_coalesce_and_reuse_cached_ttl_until_expiry() {
        let mut resolver = Resolver::default();
        resolver.positive_ttl = Duration::from_millis(60);
        resolver.negative_ttl = Duration::from_millis(35);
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

        // Immediate repeat MUST hit the in-process TTL cache without invoking lookup.
        let cached = resolver.query("example", WAIT, || false, || {
            panic!("should hit positive DNS TTL cache");
        });
        assert_eq!(cached, answer(443));

        // After positive TTL expires, lookup runs again and refreshes the cache.
        thread::sleep(Duration::from_millis(75));
        assert_eq!(
            resolver.query("example", WAIT, || false, || Err("temporary".into())),
            Err("temporary".into())
        );
        // Short negative TTL caches real resolution errors briefly...
        assert_eq!(
            resolver.query("example", WAIT, || false, || {
                panic!("should hit negative DNS TTL cache");
            }),
            Err("temporary".into())
        );
        // ...and expires promptly so recovery succeeds.
        thread::sleep(Duration::from_millis(45));
        assert_eq!(
            resolver.query("example", WAIT, || false, || answer(8443)),
            answer(8443)
        );
        // Manual invalidation forces a fresh lookup immediately.
        resolver.invalidate("example");
        assert_eq!(
            resolver.query("example", WAIT, || false, || answer(9443)),
            answer(9443)
        );
    }

    #[test]
    fn dns_cache_enforces_entry_cap_and_does_not_cache_cancellations() {
        let resolver = Resolver::default();
        for i in 0..(MAX_CACHE_ENTRIES + 32) {
            let key = format!("host-{i}.test:443\0site");
            assert_eq!(
                resolver.query(&key, WAIT, || false, move || answer((1000 + i) as u16)),
                answer((1000 + i) as u16)
            );
        }
        assert!(resolver.cache.lock().unwrap().entries.len() <= MAX_CACHE_ENTRIES);

        // Cancelled lookups must never poison the cache.
        let err = resolver.query("cancelled.test", WAIT, || true, || answer(443));
        assert!(err.unwrap_err().contains("cancelled"));
        assert!(!resolver.cache.lock().unwrap().entries.contains_key("cancelled.test"));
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

    #[test]
    fn timed_out_lookup_cannot_overwrite_newer_cached_resolution() {
        let mut resolver = Resolver::default();
        resolver.positive_ttl = Duration::from_secs(60);
        resolver.negative_ttl = Duration::from_secs(30);

        let (release_old, gate_old) = mpsc::channel();
        let (started_old_tx, started_old_rx) = mpsc::channel();
        // 1. Start slow lookup #1 that times out while still blocked in OS call.
        let r1 = resolver.clone();
        let err = r1.query(
            "superseded.test:443",
            Duration::from_millis(20),
            || false,
            move || {
                let _ = started_old_tx.send(());
                let _ = gate_old.recv_timeout(WAIT);
                answer(1111)
            },
        );
        assert!(err.unwrap_err().contains("timed out"));
        started_old_rx.recv_timeout(WAIT).unwrap();

        // 2. Start lookup #2 for the same key and let it complete and populate cache.
        assert_eq!(
            resolver.query("superseded.test:443", WAIT, || false, || answer(2222)),
            answer(2222)
        );

        // 3. Release slow lookup #1 and wait briefly for its worker to finish.
        release_old.send(()).unwrap();
        thread::sleep(Duration::from_millis(40));

        // 4. Cache must still hold lookup #2's newer address (2222), NOT 1111!
        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        assert_eq!(
            resolver.query(
                "superseded.test:443",
                WAIT,
                || false,
                move || {
                    h.fetch_add(1, Ordering::Relaxed);
                    answer(3333)
                },
            ),
            answer(2222)
        );
        assert_eq!(hits.load(Ordering::Relaxed), 0);
    }
}
