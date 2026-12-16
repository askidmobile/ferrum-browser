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
    use std::ptr::null;
    use crate::deadline::Timer;
    use std::sync::Arc;
    use std::time::Duration;

    const INFINITE: u32 = 0xFFFF_FFFF;

    #[link(name = "kernel32")]
    unsafe extern "system" {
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
        timer: Option<Timer>,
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
                let timer = Timer::new();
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
                    if let Some(timer) = &self.timer && let Some(th) = timer.arm(dur) {
                        let handles = [ev, th];
                        // SAFETY: valid timer & event handles; handles array lives for call.
                        let res = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                        if res == 0 {
                            timer.cancel();
                        }
                        return;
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
