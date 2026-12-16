//! Bound the wait behind an identical operation. Only the fact that the
//! first operation finished is shared. Waiters look up their own connection
//! or cached representation and can proceed independently after a failure.
use std::{
    collections::HashMap,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

#[derive(Default)]
struct Pending {
    done: Mutex<bool>,
    wake: Condvar,
}

#[derive(Clone, Default)]
pub(crate) struct Flights(Arc<Mutex<HashMap<String, Arc<Pending>>>>);

pub(crate) struct Leader<'a> {
    flights: &'a Flights,
    key: &'a str,
}

impl Flights {
    /// The owner drops the guard *after* publishing its result. A timed-out
    /// caller does not take ownership or remove another worker's guard.
    pub(crate) fn enter<'a>(
        &'a self,
        key: &'a str,
        limit: Duration,
        cancelled: impl Fn() -> bool,
    ) -> Option<Leader<'a>> {
        let mut active = self.0.lock().ok()?;
        if let Some(wait) = active.get(key).cloned() {
            drop(active);
            let start = Instant::now();
            let mut done = wait.done.lock().ok()?;
            while !*done && !cancelled() {
                let left = limit.saturating_sub(start.elapsed());
                if left.is_zero() {
                    break;
                }
                done = wait
                    .wake
                    .wait_timeout(done, left.min(crate::resolver::CANCEL_CHECK))
                    .ok()?
                    .0;
            }
            return None;
        }
        // Saturation should only disable coalescing, never fail a request.
        if active.len() >= 128 {
            return None;
        }
        active.insert(key.to_owned(), Arc::new(Pending::default()));
        Some(Leader { flights: self, key })
    }
}

impl Drop for Leader<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.flights.0.lock()
            && let Some(pending) = active.remove(self.key)
        {
            *pending.done.lock().unwrap_or_else(|e| e.into_inner()) = true;
            pending.wake.notify_all();
        }
    }
}
