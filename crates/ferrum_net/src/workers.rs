//! Shared transport workers keep the number of OS threads independent of the
//! number of images, scripts, frames and requests on a page.
use crate::HttpResponse;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{
    Arc, Mutex, OnceLock,
    mpsc::{self, SyncSender},
};

type Response = Result<HttpResponse, String>;
struct Job {
    fetch: Box<dyn FnOnce() -> Response + Send>,
    complete: Box<dyn FnOnce(Response) + Send>,
}

fn queue() -> &'static SyncSender<Job> {
    static POOL: OnceLock<SyncSender<Job>> = OnceLock::new();
    POOL.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Job>(512);
        let shared = Arc::new(Mutex::new(rx));
        for n in 0..12 {
            let worker = Arc::clone(&shared);
            let spawn = std::thread::Builder::new()
                .name(format!("ferrum-net-{n}"))
                .spawn(move || {
                    loop {
                        // Drop the receive lock before starting any network or callback work.
                        let next = worker.lock().unwrap_or_else(|p| p.into_inner()).recv();
                        let Ok(job) = next else {
                            break;
                        };
                        let response =
                            catch_unwind(AssertUnwindSafe(job.fetch)).unwrap_or_else(|_| {
                                Err("Network worker failed while loading the resource".into())
                            });
                        let _ = catch_unwind(AssertUnwindSafe(|| (job.complete)(response)));
                    }
                });
            if spawn.is_err() {
                break;
            }
        }
        tx
    })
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
    if let Err(error) = queue().try_send(job) {
        let (reason, job) = match error {
            mpsc::TrySendError::Disconnected(job) => ("No HTTP worker available", job),
            mpsc::TrySendError::Full(job) => ("Too many queued HTTP requests", job),
        };
        (job.complete)(Err(reason.into()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
            .map(|_| rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap())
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
}
