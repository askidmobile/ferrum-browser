//! Thread-safe, demand-paged atomic backing memory shared between WebAssembly
//! shared memories (`WebAssembly.Memory({ shared: true })`), JS `SharedArrayBuffer`,
//! JS `Atomics`, and WebAssembly `0xFE` atomic instructions.
//!
//! Allocated pages never move in memory when growing, so concurrent atomic loads,
//! stores, RMWs, and waits remain race-free without ever forming a byte slice
//! aliasing an atomic word.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use crate::types::{MAX_MEMORY_PAGES, WASM_PAGE_SIZE};

pub const MAX_SHARED_BYTES: usize = 256 * 1024 * 1024;
const PAGE_WORDS: usize = WASM_PAGE_SIZE / 8;
pub const MAX_PENDING_WAITERS: usize = 4096;

static RESERVED: AtomicUsize = AtomicUsize::new(0);

#[derive(Default)]
pub struct WaitList(Mutex<VecDeque<Weak<Waiter>>>);

pub struct Waiter {
    at: usize,
    deadline: Option<Instant>,
    notified: AtomicBool,
    gate: Mutex<()>,
    signal: Condvar,
}

impl Waiter {
    pub fn new(at: usize, deadline: Option<Instant>) -> Arc<Self> {
        Arc::new(Self {
            at,
            deadline,
            notified: AtomicBool::new(false),
            gate: Mutex::new(()),
            signal: Condvar::new(),
        })
    }

    fn expired(&self, now: Instant) -> bool {
        self.deadline.is_some_and(|d| now >= d)
    }

    pub fn ready(&self, now: Instant) -> Option<&'static str> {
        if self.notified.load(Ordering::Acquire) {
            Some("ok")
        } else if self.expired(now) {
            Some("timed-out")
        } else {
            None
        }
    }

    pub fn block(&self, interrupted: impl Fn() -> bool) -> &'static str {
        let mut guard = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let now = Instant::now();
            if let Some(result) = self.ready(now) {
                return result;
            }
            if interrupted() {
                return "timed-out";
            }
            let slice = Duration::from_millis(10);
            let length = self
                .deadline
                .map_or(slice, |d| d.saturating_duration_since(now).min(slice));
            guard = self
                .signal
                .wait_timeout(guard, length)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

impl WaitList {
    pub fn lock(&self) -> MutexGuard<'_, VecDeque<Weak<Waiter>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn notify(&self, at: usize, limit: usize) -> usize {
        if limit == 0 {
            return 0;
        }
        let mut count = 0;
        let mut queue = self.lock();
        queue.retain(|weak| {
            let Some(w) = weak.upgrade() else {
                return false;
            };
            if w.at != at || count >= limit {
                return true;
            }
            let _guard = w.gate.lock().unwrap_or_else(|e| e.into_inner());
            if !w.expired(Instant::now()) {
                w.notified.store(true, Ordering::Release);
                w.signal.notify_one();
                count += 1;
            }
            false
        });
        count
    }
}

pub struct SharedBlock {
    small: bool,
    pages: Box<[OnceLock<Box<[AtomicU64]>>]>,
    pub waiters: WaitList,
    len: AtomicUsize,
    maximum: usize,
    reserved: AtomicUsize,
    grow_lock: Mutex<()>,
}

impl std::fmt::Debug for SharedBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedBlock")
            .field("len", &self.len.load(SeqCst))
            .field("maximum", &self.maximum)
            .finish()
    }
}

impl Drop for SharedBlock {
    fn drop(&mut self) {
        let bytes = self.reserved.load(SeqCst);
        if bytes != 0 {
            RESERVED.fetch_sub(bytes, SeqCst);
        }
    }
}

fn alloc_zero_words(words: usize) -> Option<Box<[AtomicU64]>> {
    let bytes = words.checked_mul(8)?;
    RESERVED
        .try_update(SeqCst, SeqCst, |n| {
            n.checked_add(bytes).filter(|&v| v <= MAX_SHARED_BYTES)
        })
        .ok()?;
    let mut vec = Vec::new();
    if vec.try_reserve_exact(words).is_err() {
        RESERVED.fetch_sub(bytes, SeqCst);
        return None;
    }
    vec.resize_with(words, || AtomicU64::new(0));
    Some(vec.into_boxed_slice())
}

impl SharedBlock {
    pub fn allocate(initial: usize, maximum: usize) -> Option<Self> {
        if initial > maximum || maximum > MAX_SHARED_BYTES {
            return None;
        }
        let small = maximum <= WASM_PAGE_SIZE;
        let slot_count = if small {
            1
        } else {
            maximum.div_ceil(WASM_PAGE_SIZE)
        };
        let mut slots = Vec::new();
        slots.try_reserve_exact(slot_count).ok()?;
        slots.resize_with(slot_count, OnceLock::new);
        let block = Self {
            small,
            pages: slots.into_boxed_slice(),
            waiters: WaitList::default(),
            len: AtomicUsize::new(initial),
            maximum,
            reserved: AtomicUsize::new(0),
            grow_lock: Mutex::new(()),
        };
        if small {
            let words = maximum.div_ceil(8);
            if words > 0 {
                let page = alloc_zero_words(words)?;
                let _ = block.pages[0].set(page);
                block.reserved.store(words * 8, SeqCst);
            }
        } else if !block.ensure_pages_locked(initial) {
            return None;
        }
        Some(block)
    }

    fn ensure_pages_locked(&self, byte_len: usize) -> bool {
        if self.small {
            return byte_len <= self.maximum;
        }
        let need = byte_len.div_ceil(WASM_PAGE_SIZE);
        if need > self.pages.len() {
            return false;
        }
        for slot in &self.pages[..need] {
            if slot.get().is_none() {
                let Some(page) = alloc_zero_words(PAGE_WORDS) else {
                    return false;
                };
                let _ = slot.set(page);
                self.reserved.fetch_add(WASM_PAGE_SIZE, SeqCst);
            }
        }
        true
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len.load(SeqCst)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn maximum(&self) -> usize {
        self.maximum
    }

    pub fn grow(&self, n: usize) -> bool {
        if n > self.maximum {
            return false;
        }
        let _guard = self.grow_lock.lock().unwrap_or_else(|e| e.into_inner());
        let cur = self.len.load(SeqCst);
        if n < cur {
            return false;
        }
        if !self.ensure_pages_locked(n) {
            return false;
        }
        self.len.store(n, SeqCst);
        true
    }

    pub fn grow_pages(&self, delta_pages: u64, max_pages: u64) -> i64 {
        let _guard = self.grow_lock.lock().unwrap_or_else(|e| e.into_inner());
        let cur_pages = (self.len.load(SeqCst) / WASM_PAGE_SIZE) as u64;
        let Some(new_pages) = cur_pages.checked_add(delta_pages) else {
            return -1;
        };
        if new_pages > max_pages || new_pages > MAX_MEMORY_PAGES as u64 {
            return -1;
        }
        let new_bytes = new_pages as usize * WASM_PAGE_SIZE;
        if new_bytes > self.maximum || !self.ensure_pages_locked(new_bytes) {
            return -1;
        }
        self.len.store(new_bytes, SeqCst);
        cur_pages as i64
    }

    #[inline]
    fn word(&self, at: usize) -> &AtomicU64 {
        if self.small {
            &self.pages[0].get().expect("small shared page")[at / 8]
        } else {
            &self.pages[at / WASM_PAGE_SIZE]
                .get()
                .expect("allocated shared page")[(at % WASM_PAGE_SIZE) / 8]
        }
    }

    #[inline]
    pub fn load(&self, at: usize, width: usize) -> u64 {
        let shift = (at % 8) * 8;
        debug_assert!(width > 0 && at % 8 + width <= 8);
        (self.word(at).load(SeqCst) >> shift) & (u64::MAX >> ((8 - width) * 8))
    }

    #[inline]
    pub fn update(&self, at: usize, width: usize, f: impl Fn(u64) -> u64) -> u64 {
        debug_assert!(width > 0 && at % 8 + width <= 8);
        let word = self.word(at);
        let shift = (at % 8) * 8;
        let mask = (u64::MAX >> ((8 - width) * 8)) << shift;
        let mut prev = word.load(SeqCst);
        loop {
            let value = (prev & mask) >> shift;
            let next = (prev & !mask) | ((f(value) << shift) & mask);
            match word.compare_exchange_weak(prev, next, SeqCst, SeqCst) {
                Ok(_) => return value,
                Err(actual) => prev = actual,
            }
            std::hint::spin_loop();
        }
    }

    pub fn read(&self, mut at: usize, mut dst: &mut [u8]) {
        debug_assert!(at + dst.len() <= self.len());
        while !dst.is_empty() {
            let n = dst.len().min(8 - at % 8);
            dst[..n].copy_from_slice(&self.load(at, n).to_le_bytes()[..n]);
            dst = &mut dst[n..];
            at += n;
        }
    }

    pub fn write(&self, mut at: usize, mut src: &[u8]) {
        debug_assert!(at + src.len() <= self.len());
        while !src.is_empty() {
            let n = src.len().min(8 - at % 8);
            let mut part = [0u8; 8];
            part[..n].copy_from_slice(&src[..n]);
            let value = u64::from_le_bytes(part);
            if n == 8 {
                self.word(at).store(value, SeqCst);
            } else {
                self.update(at, n, |_| value);
            }
            src = &src[n..];
            at += n;
        }
    }

    pub fn fill(&self, mut at: usize, mut remaining: usize, val: u8) {
        debug_assert!(at + remaining <= self.len());
        let word_val = u64::from_le_bytes([val; 8]);
        let buf = [val; 8];
        while remaining > 0 {
            let n = remaining.min(8 - at % 8);
            if n == 8 {
                self.word(at).store(word_val, SeqCst);
            } else {
                self.write(at, &buf[..n]);
            }
            at += n;
            remaining -= n;
        }
    }

    pub fn copy_within(&self, src: usize, dst: usize, len: usize) {
        if len == 0 || src == dst {
            return;
        }
        let mut tmp = vec![0u8; len];
        self.read(src, &mut tmp);
        self.write(dst, &tmp);
    }

    /// Blocking wait for WebAssembly `memory.atomic.wait32` / `wait64`.
    /// Returns `0` (`ok`), `1` (`not-equal`), or `2` (`timed-out`).
    pub fn wait_blocking(
        &self,
        at: usize,
        width: usize,
        expected: u64,
        timeout_ns: i64,
        interrupted: impl Fn() -> bool,
    ) -> Result<i32, String> {
        let mut queue = self.waiters.lock();
        let actual = self.load(at, width);
        if actual != expected {
            return Ok(1);
        }
        if timeout_ns == 0 {
            return Ok(2);
        }
        if queue.len() >= MAX_PENDING_WAITERS {
            queue.retain(|w| w.strong_count() != 0);
        }
        if queue.len() >= MAX_PENDING_WAITERS {
            return Err(String::from("Wasm trap: too many pending atomic waits"));
        }
        let deadline = if timeout_ns < 0 {
            None
        } else {
            Instant::now().checked_add(Duration::from_nanos(timeout_ns as u64))
        };
        let waiter = Waiter::new(at, deadline);
        queue.push_back(Arc::downgrade(&waiter));
        drop(queue);
        let status = waiter.block(interrupted);
        Ok(if status == "ok" { 0 } else { 2 })
    }
}
