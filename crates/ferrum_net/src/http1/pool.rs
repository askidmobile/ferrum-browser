//! Idle HTTP/1.1 connections. Each socket is owned by exactly one exchange
//! at a time. There is no pipelining or sharing across network partitions.
use super::Head;
use crate::{HttpVersion, transport::Stream};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const MAX_IDLE: usize = 32;
const PER_ORIGIN: usize = 6;
const MAX_AGE: Duration = Duration::from_secs(15);

struct Idle {
    key: String,
    stream: Stream,
    expires: Instant,
}

#[derive(Clone, Default)]
pub struct Http1Pool(Arc<Mutex<VecDeque<Idle>>>);

impl Head {
    pub(crate) fn keep_alive(&self) -> Option<Duration> {
        if self.version != HttpVersion::Http11 || self.bodyless("GET") {
            return None;
        }
        let mut lifetime = MAX_AGE;
        for (k, v) in &self.fields {
            if k.eq_ignore_ascii_case("upgrade")
                || k.eq_ignore_ascii_case("connection")
                    && v.split(',').any(|token| {
                        token.trim().eq_ignore_ascii_case("close")
                            || token.trim().eq_ignore_ascii_case("upgrade")
                    })
            {
                return None;
            }
            if k.eq_ignore_ascii_case("keep-alive") {
                for item in v.split(',') {
                    if let Some((key, value)) = item.split_once('=')
                        && key.trim().eq_ignore_ascii_case("timeout")
                        && let Ok(secs) = value.trim().parse()
                    {
                        lifetime = lifetime.min(Duration::from_secs(secs));
                    }
                }
            }
        }
        (!lifetime.is_zero()).then_some(lifetime)
    }
}

impl Http1Pool {
    pub(crate) fn take(&self, key: &str) -> Option<Stream> {
        loop {
            let mut item = {
                let mut pool = self.0.lock().ok()?;
                let i = pool.iter().rposition(|s| s.key == key)?;
                pool.remove(i)?
            };
            // Surplus data cannot be the next response. Also reject a TLS
            // alert or a peer which has already closed an idle connection.
            if Instant::now() < item.expires && item.stream.is_idle().unwrap_or(false) {
                return Some(item.stream);
            }
        }
    }

    pub(crate) fn put(&self, key: String, stream: Stream, lifetime: Duration) {
        let Ok(mut pool) = self.0.lock() else {
            return;
        };
        let now = Instant::now();
        pool.retain(|item| item.expires > now);
        if pool.iter().filter(|item| item.key == key).count() >= PER_ORIGIN
            && let Some(i) = pool.iter().position(|item| item.key == key)
        {
            pool.remove(i);
        }
        if pool.len() >= MAX_IDLE {
            pool.pop_front();
        }
        pool.push_back(Idle {
            key,
            stream,
            expires: now + lifetime,
        });
    }
}
