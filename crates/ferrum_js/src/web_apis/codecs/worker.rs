//! One codec transform per configured decoder. A small result channel
//! prevents a slow JS consumer from accumulating decoded surfaces.
use super::bitstream::StreamFormat;
use super::*;
use ferrum_media::Decoder;
use std::{collections::VecDeque, sync::mpsc};

pub(super) enum Command {
    Configure(Option<StreamFormat>),
    Decode(Chunk),
    Flush,
}
pub(super) enum Notice {
    Configured,
    Dequeued,
    Consumed,
    Output(frame::Frame),
    Flushed,
    Error(&'static str),
}
pub(super) struct Pipe {
    pub commands: mpsc::SyncSender<Command>,
    pub notices: mpsc::Receiver<Notice>,
}
struct Permit(Arc<AtomicUsize>);
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}
type Wake = Option<Arc<dyn Fn() + Sync + Send>>;

pub(super) const MAX_PENDING: usize = 128;
pub(super) fn spawn(rt: &mut JsRuntime) -> Result<Pipe, JsVal> {
    let workers = &rt.video_codecs.workers;
    if workers
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            (n < 4).then_some(n + 1)
        })
        .is_err()
    {
        return Err(quota(rt));
    }
    let permit = Permit(workers.clone());
    let budget = rt.video_codecs.budget.clone();
    let wake = rt.requests.net_waker.clone();
    let (commands, rx) = mpsc::sync_channel(MAX_PENDING);
    let (tx, notices) = mpsc::sync_channel(2);
    std::thread::Builder::new()
        .name("ferrum-webcodecs".into())
        .spawn(move || {
            let _permit = permit;
            let mut stream = Stream {
                decoder: None,
                format: None,
                size: None,
                stamps: VecDeque::new(),
                budget,
                tx,
                wake,
            };
            while let Ok(cmd) = rx.recv() {
                let result = stream.handle(cmd);
                match result {
                    Ok(event) => {
                        if stream.send(event).is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = stream.send(Notice::Error(error));
                        // The JS state becomes closed when its error task runs,
                        // not when the decoder thread detects a failure. Keep
                        // the channel alive until then so a synchronous flush
                        // rejects with the original error, never a queue error.
                        while rx.recv().is_ok() {}
                        break;
                    }
                }
            }
        })
        .map_err(|_| quota(rt))?;
    Ok(Pipe { commands, notices })
}

struct Stream {
    decoder: Option<Decoder>,
    format: Option<StreamFormat>,
    size: Option<(u32, u32)>,
    stamps: VecDeque<Stamp>,
    budget: Arc<AtomicUsize>,
    tx: mpsc::SyncSender<Notice>,
    wake: Wake,
}
type Result<T, E = &'static str> = std::result::Result<T, E>;
impl Stream {
    fn send(&self, notice: Notice) -> Result<()> {
        self.tx.send(notice).map_err(|_| "AbortError")?;
        if let Some(wake) = &self.wake {
            wake()
        }
        Ok(())
    }
    fn handle(&mut self, cmd: Command) -> Result<Notice> {
        match cmd {
            Command::Configure(supported) => {
                self.drain()?;
                self.format = supported;
                if supported.is_none() {
                    return Err("NotSupportedError");
                }
                Ok(Notice::Configured)
            }
            Command::Flush => {
                self.drain()?;
                Ok(Notice::Flushed)
            }
            Command::Decode(c) => {
                self.send(Notice::Dequeued)?;
                let format = self.format.ok_or("EncodingError")?;
                if c.key {
                    let dim = format.dimensions(&c.data.data).ok_or("EncodingError")?;
                    if self.size != Some(dim) {
                        self.drain()?;
                        self.decoder = Some(
                            Decoder::open(&format.config(dim.0, dim.1))
                                .map_err(|_| "EncodingError")?,
                        );
                        self.size = Some(dim);
                    }
                }
                let decoder = self.decoder.as_mut().ok_or("EncodingError")?;
                decoder
                    .submit(
                        &c.data.data,
                        c.stamp.timestamp,
                        c.stamp.duration.unwrap_or(33333),
                        c.key,
                    )
                    .map_err(|_| "EncodingError")?;
                if format.visible(&c.data.data) {
                    if self.stamps.len() >= MAX_PENDING {
                        return Err("EncodingError");
                    }
                    self.stamps.push_back(c.stamp);
                }
                self.receive()?;
                Ok(Notice::Consumed)
            }
        }
    }
    fn receive(&mut self) -> Result<()> {
        while let Some(sample) = self
            .decoder
            .as_mut()
            .ok_or("EncodingError")?
            .receive()
            .map_err(|_| "EncodingError")?
        {
            let pos = self
                .stamps
                .iter()
                .position(|s| s.timestamp == sample.pts_us)
                .unwrap_or(0);
            let stamp = self.stamps.remove(pos).ok_or("EncodingError")?;
            let f = frame::Frame::decoded(sample, stamp, &self.budget, None)
                .ok_or("QuotaExceededError")?;
            self.send(Notice::Output(f))?;
        }
        Ok(())
    }
    fn drain(&mut self) -> Result<()> {
        if let Some(decoder) = self.decoder.as_mut() {
            decoder.finish().map_err(|_| "EncodingError")?;
            self.receive()?;
            if !self.stamps.is_empty() {
                return Err("EncodingError");
            }
            self.decoder = None;
            self.size = None;
        }
        Ok(())
    }
}
