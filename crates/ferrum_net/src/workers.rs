//! Shared transport workers keep the number of OS threads independent of the
//! number of images, scripts, frames and requests on a page.
//!
//! Scales dynamically up to 32 workers under burst load (bounded stack size)
//! and reclaims idle burst workers above the core pool after 30 s.
use crate::HttpResponse;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{
    Arc, Condvar, Mutex, OnceLock,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

const CORE_WORKERS: usize = 8;
const MAX_WORKERS: usize = 32;
const QUEUE_LIMIT: usize = 512;
const WORKER_STACK_BYTES: usize = 512 * 1024;
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

type Response = Result<HttpResponse, String>;
struct Job {
    fetch: Box<dyn FnOnce() -> Response + Send>,
    complete: Box<dyn FnOnce(Response) + Send>,
}

struct PoolState {
    queue: VecDeque<Job>,
    workers: usize,
    idle: usize,
}

struct Pool {
    state: Mutex<PoolState>,
    wake: Condvar,
    next_id: AtomicUsize,
}

fn pool() -> &'static Arc<Pool> {
    static POOL: OnceLock<Arc<Pool>> = OnceLock::new();
    POOL.get_or_init(|| {
        Arc::new(Pool {
            state: Mutex::new(PoolState {
                queue: VecDeque::with_capacity(64),
                workers: 0,
                idle: 0,
            }),
            wake: Condvar::new(),
            next_id: AtomicUsize::new(0),
        })
    })
}

fn spawn_worker(p: Arc<Pool>) -> bool {
    let id = p.next_id.fetch_add(1, Ordering::Relaxed);
    std::thread::Builder::new()
        .name(format!("ferrum-net-{id}"))
        .stack_size(WORKER_STACK_BYTES)
        .spawn(move || {
            loop {
                let (job, spawn_extra) = {
                    let mut st = p.state.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if let Some(job) = st.queue.pop_front() {
                            let extra = if st.queue.len() > st.idle && st.workers < MAX_WORKERS {
                                st.workers += 1;
                                true
                            } else {
                                false
                            };
                            break (Some(job), extra);
                        }
                        st.idle += 1;
                        if st.workers > CORE_WORKERS {
                            let (next, res) = p
                                .wake
                                .wait_timeout(st, IDLE_TIMEOUT)
                                .unwrap_or_else(|e| e.into_inner());
                            st = next;
                            st.idle -= 1;
                            if res.timed_out() && st.queue.is_empty() && st.workers > CORE_WORKERS {
                                st.workers -= 1;
                                break (None, false);
                            }
                        } else {
                            st = p.wake.wait(st).unwrap_or_else(|e| e.into_inner());
                            st.idle -= 1;
                        }
                    }
                };
                if spawn_extra && !spawn_worker(Arc::clone(&p)) {
                    let mut st = p.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.workers = st.workers.saturating_sub(1);
                }
                let Some(job) = job else {
                    break;
                };
                let response =
                    catch_unwind(AssertUnwindSafe(job.fetch)).unwrap_or_else(|_| {
                        Err("Network worker failed while loading the resource".into())
                    });
                let _ = catch_unwind(AssertUnwindSafe(|| (job.complete)(response)));
            }
        })
        .is_ok()
}

/// Completion is also delivered when the queue is full or a worker cannot be
/// started, so load events and script ordering cannot wait forever on a lost job.
pub fn dispatch_http(
    fetch: impl FnOnce() -> Response + Send + 'static,
    complete: impl FnOnce(Response) + Send + 'static,
) {
    let job = Job {
        fetch: Box::new(fetch),
        complete: Box::new(complete),
    };
    let p = pool();
    let should_spawn = {
        let mut st = p.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.queue.len() >= QUEUE_LIMIT {
            drop(st);
            (job.complete)(Err("Too many queued HTTP requests".into()));
            return;
        }
        st.queue.push_back(job);
        if st.idle > 0 {
            p.wake.notify_one();
        }
        if st.queue.len() > st.idle && st.workers < MAX_WORKERS {
            st.workers += 1;
            true
        } else {
            false
        }
    };
    if should_spawn && !spawn_worker(Arc::clone(p)) {
        let failed = {
            let mut st = p.state.lock().unwrap_or_else(|e| e.into_inner());
            st.workers = st.workers.saturating_sub(1);
            if st.workers == 0 {
                st.queue.drain(..).collect::<Vec<_>>()
            } else {
                p.wake.notify_one();
                Vec::new()
            }
        };
        for job in failed {
            (job.complete)(Err("No HTTP worker available".into()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Barrier, mpsc};

    #[test]
    fn failed_worker_completes_and_does_not_stall_queue() {
        let (tx, rx) = mpsc::channel();
        for i in 0..24 {
            let tx = tx.clone();
            dispatch_http(
                move || {
                    if i == 0 {
                        panic!("simulated transport failure");
                    }
                    Err("ordinary failure".into())
                },
                move |r| tx.send(r.err().unwrap()).unwrap(),
            );
        }
        drop(tx);
        let replies = (0..24)
            .map(|_| rx.recv_timeout(Duration::from_secs(5)).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            replies
                .iter()
                .filter(|s| s.contains("worker failed"))
                .count(),
            1
        );
        assert_eq!(
            replies.iter().filter(|s| s.contains("ordinary")).count(),
            23
        );
    }

    #[test]
    fn burst_of_twenty_concurrent_jobs_runs_simultaneously() {
        const BURST: usize = 20;
        // Warm up at least one worker and let it go idle before submitting the burst
        // to ensure queued demand grows the pool even while idle > 0.
        let (warm_tx, warm_rx) = mpsc::channel();
        dispatch_http(
            || Err("warm".into()),
            move |r| warm_tx.send(r.err().unwrap()).unwrap(),
        );
        assert_eq!(warm_rx.recv_timeout(Duration::from_secs(5)).unwrap(), "warm");
        std::thread::sleep(Duration::from_millis(10));

        let barrier = Arc::new(Barrier::new(BURST));
        let (tx, rx) = mpsc::channel();
        for _ in 0..BURST {
            let b = Arc::clone(&barrier);
            let tx = tx.clone();
            dispatch_http(
                move || {
                    b.wait();
                    Err("done".into())
                },
                move |r| tx.send(r.err().unwrap()).unwrap(),
            );
        }
        drop(tx);
        for _ in 0..BURST {
            assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "done");
        }
    }
}
