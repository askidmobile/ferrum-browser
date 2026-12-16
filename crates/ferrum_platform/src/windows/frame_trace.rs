//! Opt-in local presentation log for desktop performance tests. Records
//! successful submissions, not display scanout. No URLs, frame data or input.
use crate::GpuVideoOverlay;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const CAPACITY: usize = 4096;
const FLUSH_INTERVAL: Duration = Duration::from_secs(1);
const SLOW_WRITE: Duration = Duration::from_millis(16);

struct Sample {
    elapsed_us: u128,
    path: &'static str,
    serial: u64,
    width: u32,
    height: u32,
}

pub(super) struct FrameTrace {
    start: Instant,
    // Only a graceful shutdown sends None. A disconnected writer must mark
    // the trace as incomplete, even if there are no more frames after a drop.
    sender: Option<SyncSender<Option<Sample>>>,
    worker: Option<JoinHandle<()>>,
}

impl FrameTrace {
    pub(super) fn open() -> Option<Self> {
        if std::env::var_os("FERRUM_FRAME_TRACE").as_deref() != Some(std::ffi::OsStr::new("1")) {
            return None;
        }
        let name = format!("ferrum-frames-{}", std::process::id());
        let file = File::create_new(format!("{name}.csv")).ok()?;
        let diagnostics = (std::env::var_os("FERRUM_FRAME_TRACE_IO").as_deref()
            == Some(std::ffi::OsStr::new("1")))
        .then(|| File::create_new(format!("{name}.io.log")).ok())
        .flatten();
        Self::spawn(file, diagnostics, CAPACITY).ok()
    }

    fn spawn(
        output: impl Write + Send + 'static,
        diagnostics: Option<impl Write + Send + 'static>,
        capacity: usize,
    ) -> io::Result<Self> {
        let start = Instant::now();
        let (sender, receiver) = mpsc::sync_channel(capacity);
        let worker = thread::Builder::new()
            .name("frame-trace".into())
            .spawn(move || {
                let mut output = BufWriter::new(output);
                if write_rows(&mut output, diagnostics, receiver, start).is_err() {
                    // A full queue or I/O failure must not look like a slow player.
                    let _ = writeln!(output, "0,incomplete,0,0,0");
                    let _ = output.flush();
                }
            })?;
        Ok(Self {
            start,
            sender: Some(sender),
            worker: Some(worker),
        })
    }

    pub(super) fn present(&mut self, path: &'static str, video: Option<GpuVideoOverlay<'_>>) {
        let Some(sender) = &self.sender else { return };
        let (serial, width, height) = video.map_or((0, 0, 0), |v| (v.serial, v.src_w, v.src_h));
        let sample = Sample {
            elapsed_us: self.start.elapsed().as_micros(),
            path,
            serial,
            width,
            height,
        };
        if sender.try_send(Some(sample)).is_err() {
            self.sender = None;
        }
    }
}

impl Drop for FrameTrace {
    fn drop(&mut self) {
        if let Some(sender) = self.sender.take() {
            let _ = sender.send(None);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn write_rows(
    output: &mut impl Write,
    mut diagnostics: Option<impl Write>,
    receiver: Receiver<Option<Sample>>,
    start: Instant,
) -> io::Result<()> {
    writeln!(output, "elapsed_us,path,serial,width,height")?;
    output.flush()?;
    if let Some(log) = &mut diagnostics {
        let _ = writeln!(log, "elapsed_us,write_us");
    }
    let mut flushed = start;
    let mut pending = false;
    loop {
        let next = if pending {
            receiver.recv_timeout(FLUSH_INTERVAL.saturating_sub(flushed.elapsed()))
        } else {
            receiver.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        let closing = matches!(next, Ok(None));
        let begin = Instant::now();
        match next {
            Ok(Some(Sample {
                elapsed_us,
                path,
                serial,
                width,
                height,
            })) => {
                writeln!(output, "{elapsed_us},{path},{serial},{width},{height}")?;
                pending = true;
            }
            Err(RecvTimeoutError::Disconnected) => return Err(io::Error::other("trace overrun")),
            Ok(None) | Err(RecvTimeoutError::Timeout) => {}
        }
        if closing || flushed.elapsed() >= FLUSH_INTERVAL {
            output.flush()?;
            flushed = Instant::now();
            pending = false;
        }
        if let Some(log) = &mut diagnostics {
            let duration = begin.elapsed();
            if duration >= SLOW_WRITE {
                let _ = writeln!(
                    log,
                    "{},{}",
                    (begin - start).as_micros(),
                    duration.as_micros()
                );
            }
        }
        if closing {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Capture {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    impl Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct BlockedWriter {
        capture: Capture,
        entered: Option<mpsc::Sender<()>>,
        release: Receiver<()>,
    }

    impl Write for BlockedWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if let Some(entered) = self.entered.take() {
                entered.send(()).unwrap();
                self.release.recv_timeout(Duration::from_secs(3)).unwrap();
            } else {
                thread::sleep(SLOW_WRITE + Duration::from_millis(5));
            }
            self.capture.write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn blocked_disk_does_not_block_presentation_or_lose_final_rows_silently() {
        for capacity in [1, 2] {
            let capture = Capture::default();
            let diagnostics = Capture::default();
            let (entered, waiting) = mpsc::channel();
            let (release, gate) = mpsc::channel();
            let writer = BlockedWriter {
                capture: capture.clone(),
                entered: Some(entered),
                release: gate,
            };
            let mut trace = FrameTrace::spawn(writer, Some(diagnostics.clone()), capacity).unwrap();
            waiting.recv_timeout(Duration::from_secs(3)).unwrap();
            trace.present("ui", None);
            trace.present("gdi", None);
            release.send(()).unwrap();
            drop(trace);

            let csv = capture.text();
            let rows = csv.lines().collect::<Vec<_>>();
            assert_eq!(rows.len(), 3);
            assert_eq!(rows[0], "elapsed_us,path,serial,width,height");
            assert!(rows[1].ends_with(",ui,0,0,0"));
            if capacity == 1 {
                assert_eq!(rows[2], "0,incomplete,0,0,0");
            } else {
                assert!(rows[2].ends_with(",gdi,0,0,0"));
                let log = diagnostics.text();
                let (_, duration) = log.lines().nth(1).unwrap().split_once(',').unwrap();
                assert!(duration.parse::<u128>().unwrap() >= SLOW_WRITE.as_micros());
            }
        }
    }
}
