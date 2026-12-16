//! Local one-shot timers for presentation deadlines. No system-wide timer
//! resolution change, and no busy wait while the window has no work.
use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::ptr::null;
use std::time::Duration;

const HIGH_RESOLUTION: u32 = 2;
const TIMER_ACCESS: u32 = 0x0010_0002; // SYNCHRONIZE | TIMER_MODIFY_STATE

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateWaitableTimerExW(
        attrs: *const c_void,
        name: *const u16,
        flags: u32,
        access: u32,
    ) -> RawHandle;
    fn SetWaitableTimer(
        timer: RawHandle,
        due: *const i64,
        period: i32,
        completion: *const c_void,
        arg: *const c_void,
        resume: i32,
    ) -> i32;
    fn CancelWaitableTimer(timer: RawHandle) -> i32;
}

pub(crate) struct Timer(OwnedHandle);

impl Timer {
    pub(crate) fn new() -> Option<Self> {
        // SAFETY: unnamed, non-inheritable timer. On older Windows versions
        // the high-resolution flag is unsupported, so retry without it.
        unsafe {
            let mut h = CreateWaitableTimerExW(null(), null(), HIGH_RESOLUTION, TIMER_ACCESS);
            if h.is_null() {
                h = CreateWaitableTimerExW(null(), null(), 0, TIMER_ACCESS);
            }
            (!h.is_null()).then(|| Self(OwnedHandle::from_raw_handle(h)))
        }
    }

    pub(crate) fn arm(&self, duration: Duration) -> Option<RawHandle> {
        let ticks = duration.as_nanos().div_ceil(100).clamp(1, i64::MAX as u128) as i64;
        let due = -ticks; // Negative values are relative, in 100 ns units.
        let h = self.0.as_raw_handle();
        // SAFETY: the handle is owned for the duration of the wait. Windows
        // copies the relative deadline and no callback pointer is installed.
        let ok = unsafe { SetWaitableTimer(h, &due, 0, null(), null(), 0) };
        (ok != 0).then_some(h)
    }

    pub(crate) fn cancel(&self) {
        // SAFETY: the timer is owned and does not share a completion routine.
        unsafe { CancelWaitableTimer(self.0.as_raw_handle()) };
    }
}
