//! A browser window must be able to abandon a running script on Stop,
//! navigation or tab close. Each interpreter (including child frames) on
//! this tab's thread observes the current batch's ticket. A later batch
//! gets a new ticket and can run normally.
use std::cell::RefCell;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

#[derive(Default)]
struct InterruptInner {
    version: AtomicU64,
    yield_input: AtomicBool,
}

#[derive(Default, Clone)]
pub struct Interrupt(Arc<InterruptInner>);

thread_local! {
    static CURRENT:RefCell<Option<(Interrupt,u64)>>=const {RefCell::new(None)};
}

impl Interrupt {
    pub fn cancel(&self) -> u64 {
        self.0.yield_input.store(false, Ordering::Release);
        self.0.version.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }
    /// Synchronize a renderer with the latest navigation delivered by its
    /// owner. Several navigations can coalesce before one input batch.
    pub fn advance_to(&self,version:u64){
        self.0.yield_input.store(false, Ordering::Release);
        self.0.version.fetch_max(version,Ordering::AcqRel);
    }
    pub fn version(&self) -> u64 {
        self.0.version.load(Ordering::Acquire)
    }
    /// Signals a soft cooperative yield so an in-flight background timer/hydration
    /// turn pauses cleanly at the next task/checkpoint boundary to let urgent user
    /// input (such as mouse wheel scrolling) execute immediately without throwing.
    #[inline]
    pub fn request_yield(&self) {
        self.0.yield_input.store(true, Ordering::Release);
    }
    /// Clears the soft-yield flag once the pending input batch has been dequeued.
    #[inline]
    pub fn clear_yield(&self) {
        self.0.yield_input.store(false, Ordering::Release);
    }
    #[inline]
    pub fn is_yield_requested(&self) -> bool {
        self.0.yield_input.load(Ordering::Acquire)
    }
    /// Returns `true` when the active thread's interrupt ticket has been cancelled.
    #[inline]
    pub fn requested() -> bool {
        requested()
    }
    /// Returns `true` when urgent user input has requested the active background
    /// JS turn to yield cooperatively at the next safe checkpoint.
    #[inline]
    pub fn yield_requested() -> bool {
        yield_requested()
    }
    pub fn run<R>(&self, version: u64, task: impl FnOnce() -> R) -> R {
        struct Previous(Option<(Interrupt, u64)>);
        impl Drop for Previous {
            fn drop(&mut self) {
                CURRENT.set(self.0.take());
            }
        }
        let _guard = Previous(CURRENT.replace(Some((self.clone(), version))));
        task()
    }
}

#[inline]
pub(crate) fn requested() -> bool {
    CURRENT.with_borrow(|c| {
        c.as_ref()
            .is_some_and(|(control, version)| control.version() != *version)
    })
}

#[inline]
pub(crate) fn yield_requested() -> bool {
    CURRENT.with_borrow(|c| {
        c.as_ref()
            .is_some_and(|(control, _)| control.is_yield_requested())
    })
}

pub(crate) fn current() -> Option<(Interrupt, u64)> {
    CURRENT.with_borrow(|c| c.clone())
}
