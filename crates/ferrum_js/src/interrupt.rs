//! A browser window must be able to abandon a running script on Stop,
//! navigation or tab close. Each interpreter (including child frames) on
//! this tab's thread observes the current batch's ticket. A later batch
//! gets a new ticket and can run normally.
use std::cell::RefCell;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

#[derive(Default, Clone)]
pub struct Interrupt(Arc<AtomicU64>);

thread_local! {
    static CURRENT:RefCell<Option<(Interrupt,u64)>>=const {RefCell::new(None)};
}

impl Interrupt {
    pub fn cancel(&self) -> u64 {
        self.0.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }
    /// Synchronize a renderer with the latest navigation delivered by its
    /// owner. Several navigations can coalesce before one input batch.
    pub fn advance_to(&self,version:u64){
        self.0.fetch_max(version,Ordering::AcqRel);
    }
    pub fn version(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
    /// Returns `true` when the active thread's interrupt ticket has been cancelled.
    #[inline]
    pub fn requested() -> bool {
        requested()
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

pub(crate) fn current() -> Option<(Interrupt, u64)> {
    CURRENT.with_borrow(|c| c.clone())
}
