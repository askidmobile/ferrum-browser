//! Lightweight zero-dependency multi-threaded worker pool for tab subresource
//! pipelines (parallel image decoding, CSS stylesheet parsing, JS script
//! pre-parsing, WebFont decoding, and parallel pixel band processing).
//!
//! Separate lazy queues for document code, asset decoding and raster work.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;

const MAX_QUEUED_JOBS: usize = 512;
const WORKER_STACK_BYTES: usize = 4 * 1024 * 1024;

type Job = Box<dyn FnOnce() + Send + 'static>;

struct Queue {
    jobs: VecDeque<Job>,
}

pub(crate) struct TabPool {
    queue: Arc<(Mutex<Queue>, Condvar)>,
    workers: usize,
}

impl TabPool {
    // Share the former 4..=8 thread budget without making a parser wait
    // behind a full batch of image decodes already in progress.
    fn resource_pool(prefix: &str, parser: bool) -> Self {
        let total = thread::available_parallelism().map_or(4, usize::from).clamp(4, 8);
        let count = if parser { total.div_ceil(2) } else { total / 2 };
        Self::new_named(prefix, count, count)
    }

    pub(super) fn parser() -> &'static Self {
        static POOL: OnceLock<TabPool> = OnceLock::new();
        POOL.get_or_init(|| Self::resource_pool("ferrum-parse", true))
    }

    pub(super) fn assets() -> &'static Self {
        static POOL: OnceLock<TabPool> = OnceLock::new();
        POOL.get_or_init(|| Self::resource_pool("ferrum-decode", false))
    }

    /// Dedicated CPU-only band rasterization pool (`2..=8` threads), isolated from
    /// blocking network/resource tasks so paint threads never wait behind socket I/O.
    pub(crate) fn raster() -> &'static Self {
        static RASTER_POOL: OnceLock<TabPool> = OnceLock::new();
        RASTER_POOL.get_or_init(|| Self::new_named("ferrum-raster", 2, 8))
    }

    fn new_named(prefix: &str, min_workers: usize, max_workers: usize) -> Self {
        let target = thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(min_workers)
            .clamp(min_workers, max_workers);
        let queue = Arc::new((
            Mutex::new(Queue {
                jobs: VecDeque::with_capacity(64),
            }),
            Condvar::new(),
        ));
        let mut spawned = 0usize;
        for idx in 0..target {
            let shared = Arc::clone(&queue);
            let res = thread::Builder::new()
                .name(format!("{prefix}-{idx}"))
                .stack_size(WORKER_STACK_BYTES)
                .spawn(move || worker_loop(shared));
            if res.is_ok() {
                spawned += 1;
            }
        }
        Self {
            queue,
            workers: spawned,
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn worker_count(&self) -> usize {
        self.workers
    }

    /// Dispatches a background job to the worker pool. If the queue is saturated
    /// or no worker threads could be created, executes the job inline safely.
    pub(crate) fn spawn<F>(&self, job: F)
    where
        F: FnOnce() + Send + 'static,
    {
        if self.workers == 0 {
            let _ = catch_unwind(AssertUnwindSafe(job));
            return;
        }
        let mut guard = self.queue.0.lock().unwrap_or_else(|e| e.into_inner());
        if guard.jobs.len() >= MAX_QUEUED_JOBS {
            drop(guard);
            let _ = catch_unwind(AssertUnwindSafe(job));
            return;
        }
        guard.jobs.push_back(Box::new(job));
        self.queue.1.notify_one();
    }

    /// Evaluates `f` across `items` in parallel using the persistent worker pool
    /// while preserving exact input order. The calling thread also participates
    /// in work-stealing so recursive or saturated calls never deadlock.
    pub(crate) fn parallel_map<T, R, F>(&self, items: Vec<T>, f: F) -> Vec<R>
    where
        T: Send + 'static,
        R: Send + 'static,
        F: Fn(T) -> R + Send + Sync + 'static,
    {
        let len = items.len();
        if len <= 1 || self.workers == 0 {
            return items.into_iter().map(f).collect();
        }

        let slots: Vec<Mutex<Option<T>>> = items.into_iter().map(|it| Mutex::new(Some(it))).collect();
        let results: Vec<Mutex<Option<R>>> = (0..len).map(|_| Mutex::new(None)).collect();
        let next = AtomicUsize::new(0);
        let remaining = Arc::new((Mutex::new(len), Condvar::new()));

        let state = Arc::new(MapState {
            slots,
            results,
            next,
            remaining: Arc::clone(&remaining),
            f,
        });

        // Wake up to `min(workers, len - 1)` pool helpers; caller acts as worker 0.
        let helpers = self.workers.min(len - 1);
        for _ in 0..helpers {
            let st = Arc::clone(&state);
            let mut guard = self.queue.0.lock().unwrap_or_else(|e| e.into_inner());
            if guard.jobs.len() < MAX_QUEUED_JOBS {
                guard.jobs.push_back(Box::new(move || st.drain()));
                self.queue.1.notify_one();
            }
        }

        // Calling thread steals work until queue is empty.
        state.drain();

        // Wait for any helper still finishing its last item.
        {
            let mut rem = remaining.0.lock().unwrap_or_else(|e| e.into_inner());
            while *rem > 0 {
                rem = remaining.1.wait(rem).unwrap_or_else(|e| e.into_inner());
            }
        }

        let mut out = Vec::with_capacity(len);
        for slot in &state.results {
            if let Some(val) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                out.push(val);
            }
        }
        out
    }

    /// Splits a 2D pixel/row buffer (`data.len() == rows * row_len`) into `2..=workers`
    /// disjoint horizontal row bands when `data.len() >= min_elems` and invokes
    /// `f(start_row, band_slice)` in parallel across the persistent `TabPool`
    /// worker threads (with work-stealing by the caller and zero OS thread spawns).
    pub(crate) fn parallel_bands_mut<T, F>(
        &self,
        data: &mut [T],
        row_len: usize,
        min_elems: usize,
        f: F,
    ) where
        T: Send + 'static,
        F: Fn(usize, &mut [T]) + Sync,
    {
        if row_len == 0 || data.is_empty() {
            return;
        }
        let raster_pool = Self::raster();
        let rows = data.len() / row_len;
        let usable = rows * row_len;
        if usable < min_elems || rows < 8 || raster_pool.workers < 2 {
            f(0, &mut data[..usable]);
            return;
        }
        let max_by_work = (usable / min_elems.max(1)).max(2);
        let bands = (raster_pool.workers + 1)
            .min(8)
            .min(max_by_work)
            .min(rows / 4)
            .max(1);
        if bands <= 1 {
            f(0, &mut data[..usable]);
            return;
        }
        let rows_per_band = rows.div_ceil(bands);
        let elems_per_band = rows_per_band * row_len;

        let mut raw_bands: Vec<(usize, usize, usize)> = Vec::with_capacity(bands);
        {
            let mut rest = &mut data[..usable];
            let mut row_off = 0usize;
            while !rest.is_empty() {
                let take = elems_per_band.min(rest.len());
                let (head, tail) = rest.split_at_mut(take);
                let band_rows = take / row_len;
                raw_bands.push((row_off, head.as_mut_ptr() as usize, head.len()));
                row_off += band_rows;
                rest = tail;
            }
        }
        let actual_bands = raw_bands.len();
        if actual_bands <= 1 {
            f(0, &mut data[..usable]);
            return;
        }

        let dyn_f: &(dyn Fn(usize, &mut [T]) + Sync) = &f;
        // Store raw fat-pointer words and reconstruct the reference ONLY inside
        // claimed bands (`idx < actual_bands`) while the caller is parked on
        // `remaining_bands > 0`. Late-waking helpers (`idx >= actual_bands`)
        // exit immediately without touching `f_raw` or `raw_bands`, so a caller
        // that steals all bands returns in 0.00 ms without waiting on busy threads!
        let f_raw: [usize; 2] = unsafe { std::mem::transmute(dyn_f) };

        let state = Arc::new(BandStealState::<T> {
            bands: raw_bands,
            next: AtomicUsize::new(0),
            f_raw,
            remaining_bands: (Mutex::new(actual_bands), Condvar::new()),
            _marker: std::marker::PhantomData,
        });

        let helpers = raster_pool.workers.min(actual_bands - 1);
        {
            let mut guard = raster_pool.queue.0.lock().unwrap_or_else(|e| e.into_inner());
            let max_q = (raster_pool.workers * 4).min(MAX_QUEUED_JOBS);
            for _ in 0..helpers {
                if guard.jobs.len() >= max_q {
                    break;
                }
                let st = Arc::clone(&state);
                guard.jobs.push_back(Box::new(move || st.drain_bands()));
                raster_pool.queue.1.notify_one();
            }
        }

        // Calling thread steals bands immediately so even a busy pool never stalls.
        state.drain_bands();

        // Wait only until all `actual_bands` have completed (NOT unpopped queue entries!).
        let mut rem = state
            .remaining_bands
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        while *rem > 0 {
            rem = state
                .remaining_bands
                .1
                .wait(rem)
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct BandStealState<T: Send + 'static> {
    bands: Vec<(usize, usize, usize)>,
    next: AtomicUsize,
    f_raw: [usize; 2],
    remaining_bands: (Mutex<usize>, Condvar),
    _marker: std::marker::PhantomData<fn(&mut [T])>,
}

struct BandDoneGuard<'a, T: Send + 'static>(&'a BandStealState<T>);

impl<T: Send + 'static> Drop for BandDoneGuard<'_, T> {
    fn drop(&mut self) {
        let mut rem = self
            .0
            .remaining_bands
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *rem = rem.saturating_sub(1);
        if *rem == 0 {
            self.0.remaining_bands.1.notify_all();
        }
    }
}

impl<T: Send + 'static> BandStealState<T> {
    fn drain_bands(&self) {
        let len = self.bands.len();
        loop {
            let idx = self.next.fetch_add(1, Ordering::AcqRel);
            if idx >= len {
                break;
            }
            let _band_done = BandDoneGuard(self);
            let (start_row, ptr_addr, slice_len) = self.bands[idx];
            // SAFETY: `idx < len` guarantees `remaining_bands > 0`, so the caller's
            // stack frame (`f` and `data`) is strictly live until `_band_done` drops
            // after `f` returns and `slice` + `f_ref` go out of scope; each `idx` is
            // claimed by at most one thread via `fetch_add(1, AcqRel)`.
            unsafe {
                let f_ref: &(dyn Fn(usize, &mut [T]) + Sync) = std::mem::transmute(self.f_raw);
                let slice = std::slice::from_raw_parts_mut(ptr_addr as *mut T, slice_len);
                let _ = catch_unwind(AssertUnwindSafe(|| f_ref(start_row, slice)));
            }
        }
    }
}

struct MapState<T, R, F> {
    slots: Vec<Mutex<Option<T>>>,
    results: Vec<Mutex<Option<R>>>,
    next: AtomicUsize,
    remaining: Arc<(Mutex<usize>, Condvar)>,
    f: F,
}

impl<T, R, F> MapState<T, R, F>
where
    T: Send,
    R: Send,
    F: Fn(T) -> R + Sync,
{
    fn drain(&self) {
        let len = self.slots.len();
        loop {
            let idx = self.next.fetch_add(1, Ordering::Relaxed);
            if idx >= len {
                break;
            }
            let item = self.slots[idx]
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            if let Some(val) = item {
                let res = catch_unwind(AssertUnwindSafe(|| (self.f)(val)));
                if let Ok(mapped) = res {
                    *self.results[idx].lock().unwrap_or_else(|e| e.into_inner()) = Some(mapped);
                }
            }
            let mut rem = self.remaining.0.lock().unwrap_or_else(|e| e.into_inner());
            *rem = rem.saturating_sub(1);
            if *rem == 0 {
                self.remaining.1.notify_all();
            }
        }
    }
}

fn worker_loop(shared: Arc<(Mutex<Queue>, Condvar)>) {
    loop {
        let job = {
            let mut guard = shared.0.lock().unwrap_or_else(|e| e.into_inner());
            while guard.jobs.is_empty() {
                guard = shared.1.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            guard.jobs.pop_front()
        };
        if let Some(task) = job {
            let _ = catch_unwind(AssertUnwindSafe(task));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn parsing_and_decode_do_not_share_a_queue_or_workers() {
        let parser = TabPool::parser();
        let assets = TabPool::assets();
        assert!(!Arc::ptr_eq(&parser.queue, &assets.queue));
        assert!(!Arc::ptr_eq(&parser.queue, &TabPool::raster().queue));
        assert!((4..=8).contains(&(parser.worker_count() + assets.worker_count())));
        let (tx, rx) = mpsc::channel();
        for pool in [parser, assets] {
            let tx = tx.clone();
            pool.spawn(move || {
                tx.send(thread::current().name().unwrap_or("").to_owned()).unwrap()
            });
        }
        drop(tx);
        let names = rx.into_iter().collect::<Vec<_>>();
        assert!(names.iter().any(|n| n.starts_with("ferrum-parse-")));
        assert!(names.iter().any(|n| n.starts_with("ferrum-decode-")));
    }

    #[test]
    fn spawn_runs_jobs_and_survives_panics() {
        let pool = TabPool::assets();
        assert!(pool.worker_count() >= 2);
        let (tx, rx) = mpsc::channel();
        pool.spawn(|| panic!("intentional panic must not kill pool worker"));
        for i in 0..16u32 {
            let tx = tx.clone();
            pool.spawn(move || {
                let _ = tx.send(i * i);
            });
        }
        drop(tx);
        let mut got: Vec<u32> = rx.iter().collect();
        got.sort_unstable();
        let expected: Vec<u32> = (0..16u32).map(|i| i * i).collect();
        assert_eq!(got, expected);
    }

    #[test]
    fn parallel_map_preserves_order() {
        let pool = TabPool::parser();
        let input: Vec<u64> = (0..64).collect();
        let out = pool.parallel_map(input, |x| x.wrapping_mul(2654435761) ^ 0xA5A5);
        assert_eq!(out.len(), 64);
        for (i, &v) in out.iter().enumerate() {
            assert_eq!(v, (i as u64).wrapping_mul(2654435761) ^ 0xA5A5);
        }
    }

    #[test]
    fn parallel_bands_mut_covers_every_row_once() {
        let pool = TabPool::raster();
        let (w, h) = (1000usize, 500usize);
        let mut buf = vec![0u32; w * h];
        pool.parallel_bands_mut(&mut buf, w, 400_000, |start_row, band| {
            for (local_r, row) in band.chunks_exact_mut(w).enumerate() {
                let y = (start_row + local_r) as u32;
                for (x, px) in row.iter_mut().enumerate() {
                    *px = (y << 16) | (x as u32);
                }
            }
        });
        for y in 0..h {
            assert_eq!(buf[y * w], (y as u32) << 16);
            assert_eq!(buf[y * w + (w - 1)], ((y as u32) << 16) | (w as u32 - 1));
        }
    }
}
