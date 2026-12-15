//! High-resolution cancellable wait primitive for smooth media pacing.
//! On Windows uses an unnamed `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` timer
//! paired with an auto-reset event so playback threads wake within ~0.5 ms
//! of frame deadlines while remaining instantly interruptible on seek/pause.
use std::sync::Arc;
use std::time::Duration;

#[cfg(windows)]
mod imp {
    use core::ffi::c_void;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::ptr::{null, null_mut};
    use std::sync::Arc;
    use std::time::Duration;

    const CREATE_WAITABLE_TIMER_HIGH_RESOLUTION: u32 = 0x0000_0002;
    const TIMER_ACCESS: u32 = 0x0010_0002; // SYNCHRONIZE | TIMER_MODIFY_STATE
    const INFINITE: u32 = 0xFFFF_FFFF;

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
            due_time: *const i64,
            period: i32,
            completion: *const c_void,
            arg: *const c_void,
            resume: i32,
        ) -> i32;
        fn CancelWaitableTimer(timer: RawHandle) -> i32;
        fn CreateEventW(
            attrs: *const c_void,
            manual_reset: i32,
            initial_state: i32,
            name: *const u16,
        ) -> RawHandle;
        fn SetEvent(event: RawHandle) -> i32;
        fn WaitForSingleObject(handle: RawHandle, ms: u32) -> u32;
        fn WaitForMultipleObjects(
            count: u32,
            handles: *const RawHandle,
            wait_all: i32,
            ms: u32,
        ) -> u32;
    }

    pub struct Signal(OwnedHandle);
    impl Signal {
        pub fn wake(&self) {
            // SAFETY: handle is valid for the lifetime of Signal.
            unsafe {
                let _ = SetEvent(self.0.as_raw_handle());
            }
        }
    }

    pub struct Waiter {
        event: Arc<Signal>,
        timer: Option<OwnedHandle>,
    }
    impl Waiter {
        pub fn pair() -> Option<(Self, Arc<Signal>)> {
            // SAFETY: unnamed local kernel objects; non-null handles are owned once.
            unsafe {
                let raw_event = CreateEventW(null(), 0, 0, null());
                if raw_event.is_null() {
                    return None;
                }
                let signal = Arc::new(Signal(OwnedHandle::from_raw_handle(raw_event)));
                let raw_timer = CreateWaitableTimerExW(
                    null(),
                    null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ACCESS,
                );
                let raw_timer = if raw_timer.is_null() {
                    // Fallback for Windows versions prior to 1803.
                    CreateWaitableTimerExW(null(), null(), 0, TIMER_ACCESS)
                } else {
                    raw_timer
                };
                let timer = (!raw_timer.is_null()).then(|| OwnedHandle::from_raw_handle(raw_timer));
                Some((
                    Self {
                        event: Arc::clone(&signal),
                        timer,
                    },
                    signal,
                ))
            }
        }

        pub fn wait(&self, timeout: Option<Duration>) {
            let ev = self.event.0.as_raw_handle();
            match timeout {
                None => {
                    // SAFETY: valid event handle.
                    unsafe {
                        let _ = WaitForSingleObject(ev, INFINITE);
                    }
                }
                Some(dur) if dur.is_zero() => {
                    // SAFETY: poll and consume any pending wakeup without blocking.
                    unsafe {
                        let _ = WaitForSingleObject(ev, 0);
                    }
                }
                Some(dur) => {
                    if let Some(timer) = &self.timer {
                        let ticks = dur
                            .as_nanos()
                            .div_ceil(100)
                            .clamp(1, i64::MAX as u128) as i64;
                        let due = -ticks;
                        let th = timer.as_raw_handle();
                        // SAFETY: valid timer & event handles; handles array lives for call.
                        unsafe {
                            if SetWaitableTimer(th, &due, 0, null(), null_mut(), 0) != 0 {
                                let handles = [ev, th];
                                let res = WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE);
                                if res == 0 {
                                    let _ = CancelWaitableTimer(th);
                                }
                                return;
                            }
                        }
                    }
                    let ms = dur.as_millis().clamp(1, (INFINITE - 1) as u128) as u32;
                    // SAFETY: valid event handle.
                    unsafe {
                        let _ = WaitForSingleObject(ev, ms);
                    }
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    pub struct Signal {
        flag: Mutex<bool>,
        cv: Condvar,
    }
    impl Signal {
        pub fn wake(&self) {
            let mut f = self.flag.lock().unwrap_or_else(|e| e.into_inner());
            *f = true;
            self.cv.notify_one();
        }
    }

    pub struct Waiter {
        signal: Arc<Signal>,
    }
    impl Waiter {
        pub fn pair() -> Option<(Self, Arc<Signal>)> {
            let signal = Arc::new(Signal {
                flag: Mutex::new(false),
                cv: Condvar::new(),
            });
            Some((
                Self {
                    signal: Arc::clone(&signal),
                },
                signal,
            ))
        }
        pub fn wait(&self, timeout: Option<Duration>) {
            let mut f = self.signal.flag.lock().unwrap_or_else(|e| e.into_inner());
            if *f {
                *f = false;
                return;
            }
            match timeout {
                None => {
                    while !*f {
                        f = self.signal.cv.wait(f).unwrap_or_else(|e| e.into_inner());
                    }
                    *f = false;
                }
                Some(dur) if dur.is_zero() => {}
                Some(dur) => {
                    let (mut guard, _) = self
                        .signal
                        .cv
                        .wait_timeout(f, dur)
                        .unwrap_or_else(|e| e.into_inner());
                    *guard = false;
                }
            }
        }
    }
}

/// Thread-safe handle that wakes a paired [`Waiter`].
#[derive(Clone)]
pub struct WakeSignal(Option<Arc<imp::Signal>>);
impl WakeSignal {
    pub fn wake(&self) {
        if let Some(s) = &self.0 {
            s.wake();
        }
    }
}

/// High-resolution interruptible waiter for media decode/presentation loops.
pub struct Waiter(Option<imp::Waiter>);
impl Waiter {
    pub fn pair() -> (Self, WakeSignal) {
        match imp::Waiter::pair() {
            Some((w, s)) => (Self(Some(w)), WakeSignal(Some(s))),
            None => (Self(None), WakeSignal(None)),
        }
    }
    pub fn wait(&self, timeout: Option<Duration>) {
        if let Some(w) = &self.0 {
            w.wait(timeout);
        } else {
            match timeout {
                Some(d) => std::thread::park_timeout(d),
                None => std::thread::park(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn waiter_wakes_promptly_on_signal_and_timeout() {
        let (waiter, signal) = Waiter::pair();
        let t0 = Instant::now();
        waiter.wait(Some(Duration::from_millis(4)));
        assert!(t0.elapsed() < Duration::from_millis(200));

        let sig = signal.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            sig.wake();
        });
        let t1 = Instant::now();
        waiter.wait(Some(Duration::from_secs(5)));
        assert!(t1.elapsed() < Duration::from_secs(1));
        handle.join().unwrap();
    }
}
