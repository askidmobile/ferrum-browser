//! Advisory CPU pressure for work that would otherwise wait for helpers.
use std::cell::Cell;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Default)]
struct Sample {
    at: Option<Instant>,
    ticks: Option<(u64, u64)>,
    busy: bool,
}

impl Sample {
    fn update(&mut self, now: Instant, read: impl FnOnce() -> Option<(u64, u64)>) -> bool {
        let age = self.at.map(|at| now.saturating_duration_since(at));
        if age.is_some_and(|dt| dt < Duration::from_millis(80)) {
            return self.busy;
        }
        let next = read();
        let prev = self.ticks;
        self.at = Some(now);
        self.ticks = next;
        // Ignore long gaps between frames, counter resets and failed samples.
        // Hysteresis avoids toggling at the threshold on every update.
        self.busy = match (age, prev, next) {
            (Some(dt), Some((idle, total)), Some((i, t)))
                if dt <= Duration::from_secs(2)
                    && t > total
                    && i >= idle
                    && i - idle <= t - total =>
            {
                let fraction = (i - idle) as f64 / (t - total) as f64;
                fraction < if self.busy { 0.40 } else { 0.25 }
            }
            _ => false,
        };
        self.busy
    }
}

/// Returns true when the system has little CPU time left for extra workers.
/// Read on the owner thread. Never sleep, wait for a sampler or spawn a thread.
pub fn cpu_saturated() -> bool {
    thread_local! {
        static LAST: Cell<Sample> = Cell::new(Sample::default());
    }
    LAST.with(|state| {
        let mut sample = state.get();
        let busy = sample.update(Instant::now(), cpu_times);
        state.set(sample);
        busy
    })
}

#[cfg(windows)]
fn cpu_times() -> Option<(u64, u64)> {
    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    impl FileTime {
        fn ticks(self) -> u64 {
            (u64::from(self.high) << 32) | u64::from(self.low)
        }
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetSystemTimes(idle: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
    }
    let mut idle = FileTime::default();
    let mut kernel = FileTime::default();
    let mut user = FileTime::default();
    // SAFETY: three distinct writable FILETIME outputs live throughout the call.
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return None;
    }
    // Windows includes idle ticks in kernel time.
    Some((idle.ticks(), kernel.ticks().checked_add(user.ticks())?))
}

#[cfg(not(windows))]
fn cpu_times() -> Option<(u64, u64)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressure_is_rate_limited_and_recovers_with_headroom() {
        let mut sample = Sample::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert!(!sample.update(start, || Some((0, 100))));
        assert!(sample.update(at(100), || Some((20, 200))));
        assert!(sample.update(at(150), || panic!("sampled too early")));
        assert!(sample.update(at(200), || Some((52, 300))));
        assert!(!sample.update(at(300), || Some((92, 400))));
        assert!(!sample.update(at(400), || Some((124, 500))));
        assert!(sample.update(at(500), || Some((124, 600))));
        assert!(!sample.update(at(600), || None));
        assert!(!sample.update(at(700), || Some((130, 700))));
        assert!(!sample.update(at(800), || Some((2, 40))));
        assert!(sample.update(at(900), || Some((3, 100))));
        assert!(!sample.update(at(4000), || Some((4, 200))));
    }

    #[cfg(windows)]
    #[test]
    fn windows_reports_idle_in_total_cpu_time() {
        let (idle, total) = cpu_times().unwrap();
        assert!(idle <= total && total > 0);
    }
}
