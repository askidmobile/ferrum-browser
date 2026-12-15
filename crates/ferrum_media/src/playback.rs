//! Decoupled audio and video playback workers. A dedicated audio thread keeps
//! WASAPI continuously fed and drives the master hardware clock (`IAudioClock`),
//! preventing video decode or JS stalls from starving sound. The video worker
//! maintains a bounded lookahead queue with pooled RGBA buffers and high-res
//! frame pacing; a single replaceable frame crosses into the document.
use crate::{
    audio,
    remote::{Cancel, Remote},
    *,
};
use ferrum_net::{HttpClient, HttpRequest};
use ferrum_platform::media::{AudioOutput, Waiter, WakeSignal};
use std::{
    collections::VecDeque,
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub enum Source {
    Segmented(segments::Feed),
    Memory(Arc<[u8]>),
    Network(Box<(HttpClient, HttpRequest)>),
}
impl Source {
    pub fn network(client: HttpClient, request: HttpRequest) -> Self {
        Self::Network(Box::new((client, request)))
    }
}

#[derive(Clone)]
pub struct Picture {
    pub pts: i64,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
    pub nv12: Option<Nv12Frame>,
    pub serial: u64,
}

impl Picture {
    /// Returns tightly-packed RGBA pixels, lazily converting from raw NV12 planes
    /// if CPU conversion was skipped for direct GPU NV12 video compositing.
    pub fn to_rgba(&self) -> Option<Arc<[u8]>> {
        let expected = (self.width as usize)
            .checked_mul(self.height as usize)?
            .checked_mul(4)?;
        if expected > 0 && self.rgba.len() == expected {
            return Some(Arc::clone(&self.rgba));
        }
        let nv12 = self.nv12.as_ref()?;
        if !nv12.is_valid() || nv12.stride_y == 0 {
            return None;
        }
        let rows = (nv12.uv_offset / nv12.stride_y as usize) as u32;
        let sample = Sample {
            format: Format::Nv12 {
                width: nv12.width,
                height: nv12.height,
                pitch: nv12.stride_y,
                rows,
                bt709: nv12.bt709,
                full: nv12.full_range,
            },
            pts_us: self.pts,
            duration_us: 0,
            data: nv12.data.to_vec(),
        };
        sample.rgba().ok().map(Arc::from)
    }
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub ready: bool,
    pub running: bool,
    pub waiting: bool,
    pub ended: bool,
    pub seeking: bool,
    pub position: i64,
    pub duration: i64,
    pub buffered: Vec<(i64, i64)>,
    pub picture: Option<Picture>,
    pub origin_tainted: bool,
    pub decoded: u64,
    pub dropped: u64,
    pub failed: Option<String>,
    pub audio_error: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
struct Controls {
    play: bool,
    seek: Option<i64>,
    gain: f32,
    rate: f64,
}
struct Shared {
    status: Snapshot,
    controls: Controls,
}
type FrameWaker = Arc<dyn Fn() + Send + Sync>;

struct State {
    shared: Mutex<Shared>,
    cancel: Cancel,
    video_wake: WakeSignal,
    audio_wake: WakeSignal,
    on_frame: Mutex<Option<FrameWaker>>,
    gpu_nv12_mode: AtomicBool,
    frame_serial: AtomicU64,
}
impl State {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn wake_all(&self) {
        self.video_wake.wake();
        self.audio_wake.wake();
    }
    fn notify_frame(&self) {
        let cb = self
            .on_frame
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(cb) = cb {
            cb();
        }
    }
}

const MAX_WORKERS: usize = 12;
const LOOKAHEAD_FRAMES: usize = 3;
const RGBA_POOL_SLOTS: usize = 4;
const MAX_NORMAL_DECODES_PER_TICK: usize = 16;
const KEYFRAME_SKIP_THRESHOLD_US: i64 = 500_000;

static NEXT_PLAYER_ID: AtomicU64 = AtomicU64::new(1);

fn next_player_id() -> u64 {
    loop {
        let raw = NEXT_PLAYER_ID.fetch_add(1, Ordering::Relaxed) & 0x00FF_FFFF;
        if raw != 0 {
            return raw;
        }
    }
}

static WORKERS: AtomicUsize = AtomicUsize::new(0);
struct Permit;
impl Permit {
    fn get() -> Res<Self> {
        WORKERS
            .try_update(Ordering::AcqRel, Ordering::Relaxed, |n| {
                (n < MAX_WORKERS).then_some(n + 1)
            })
            .map(|_| Self)
            .map_err(|_| "Active media element limit reached".to_string())
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        WORKERS.fetch_sub(1, Ordering::Release);
    }
}

pub struct Player {
    state: Arc<State>,
}
impl Player {
    pub fn open(source: Source) -> Res<Self> {
        let permit = Permit::get()?;
        let (video_waiter, video_wake) = Waiter::pair();
        let (audio_waiter, audio_wake) = Waiter::pair();
        let state = Arc::new(State {
            shared: Mutex::new(Shared {
                status: Snapshot::default(),
                controls: Controls {
                    play: false,
                    gain: 1.,
                    seek: None,
                    rate: 1.,
                },
            }),
            cancel: Cancel::default(),
            video_wake,
            audio_wake,
            on_frame: Mutex::new(None),
            gpu_nv12_mode: AtomicBool::new(false),
            frame_serial: AtomicU64::new(0),
        });
        let handle = state.clone();
        thread::Builder::new()
            .name("ferrum-media".into())
            .stack_size(4 * 1024 * 1024)
            .spawn(move || {
                let _permit = permit;
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run(source, &handle, video_waiter, audio_waiter)
                }))
                .unwrap_or_else(|_| Err("Playback worker failed".into()));
                if let Err(error) = result {
                    let mut s = handle.lock();
                    s.status.failed = Some(error);
                    s.status.running = false;
                    s.status.seeking = false;
                    s.controls.play = false;
                    drop(s);
                    handle.notify_frame();
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { state })
    }
    pub fn set_frame_waker(&self, waker: Arc<dyn Fn() + Send + Sync>) {
        *self
            .state
            .on_frame
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(waker);
    }
    /// Enables/disables zero-CPU-conversion NV12 frame delivery for GPU D3D11
    /// video compositing. Lock-free and never disturbs the audio worker clock.
    pub fn set_gpu_nv12_mode(&self, enabled: bool) {
        self.state.gpu_nv12_mode.store(enabled, Ordering::Release);
    }
    /// Latest published video frame serial (lock-free atomic read).
    pub fn frame_serial(&self) -> u64 {
        self.state.frame_serial.load(Ordering::Acquire)
    }
    pub fn snapshot(&self) -> Snapshot {
        self.state.lock().status.clone()
    }
    pub fn play(&self) {
        let mut s = self.state.lock();
        if s.status.ended {
            s.controls.seek = Some(0);
            s.status.seeking = true;
            s.status.ended = false;
        }
        s.controls.play = true;
        drop(s);
        self.state.wake_all();
    }
    pub fn pause(&self) {
        self.state.lock().controls.play = false;
        self.state.wake_all();
    }
    pub fn seek(&self, us: i64) {
        let mut s = self.state.lock();
        s.controls.seek = Some(us.max(0));
        s.status.seeking = true;
        s.status.ended = false;
        drop(s);
        self.state.wake_all();
    }
    pub fn configure(&self, gain: f32, rate: f64) {
        if !gain.is_finite() || !rate.is_finite() {
            return;
        }
        let mut s = self.state.lock();
        let new = Controls {
            gain: gain.clamp(0., 1.),
            rate: rate.clamp(0.25, 4.),
            ..s.controls
        };
        if s.controls != new {
            s.controls = new;
            drop(s);
            self.state.wake_all();
        }
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        self.state.cancel.stop();
        self.state.wake_all();
    }
}

#[derive(Clone)]
enum SourceHandle {
    Memory(Arc<[u8]>),
    Segmented(segments::View),
    Network(Arc<Mutex<Remote>>),
}
impl Bytes for SourceHandle {
    fn size(&self) -> u64 {
        match self {
            Self::Memory(data) => data.size(),
            Self::Segmented(view) => view.size(),
            Self::Network(remote) => remote.lock().unwrap_or_else(|e| e.into_inner()).size(),
        }
    }
    fn tainted(&self) -> bool {
        match self {
            Self::Memory(_) | Self::Segmented(_) => false,
            Self::Network(remote) => remote.lock().unwrap_or_else(|e| e.into_inner()).tainted(),
        }
    }
    fn read(&mut self, at: u64, len: usize) -> Res<Vec<u8>> {
        match self {
            Self::Memory(data) => data.read(at, len),
            Self::Segmented(view) => view.read(at, len),
            Self::Network(remote) => remote
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .read(at, len),
        }
    }
    fn buffered(&self, from: u64, to: u64) -> bool {
        match self {
            Self::Memory(data) => data.buffered(from, to),
            Self::Segmented(view) => view.buffered(from, to),
            Self::Network(remote) => remote
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .buffered(from, to),
        }
    }
}

struct Stream {
    track: Track,
    codec: Option<Decoder>,
    description: u8,
    index: usize,
    draining: bool,
}
impl Stream {
    fn decoder(track: &Track, description: u8) -> Res<Option<Decoder>> {
        match &track.description(description)?.format {
            Encoding::Encoded(config) => Decoder::open(config).map(Some),
            Encoding::Pcm { .. } => Ok(None),
        }
    }
    fn open(track: Track) -> Res<Self> {
        let description = track.frames.first().map_or(0, |f| f.description);
        let codec = Self::decoder(&track, description)?;
        Ok(Self {
            track,
            codec,
            description,
            index: 0,
            draining: false,
        })
    }
    fn seek(&mut self, t: i64) -> Res<()> {
        self.index = self.track.seek(t);
        let description = self
            .track
            .frames
            .get(self.index)
            .map_or(0, |f| f.description);
        if self.description != description {
            self.codec = Self::decoder(&self.track, description)?;
            self.description = description;
        } else if let Some(c) = &mut self.codec {
            c.flush()?;
        }
        self.draining = false;
        Ok(())
    }
    fn jump_to_frame(&mut self, index: usize) -> Res<()> {
        self.index = index;
        let description = self
            .track
            .frames
            .get(self.index)
            .map_or(self.description, |f| f.description);
        if self.description != description {
            self.codec = Self::decoder(&self.track, description)?;
            self.description = description;
        } else if let Some(c) = &mut self.codec {
            c.flush()?;
        }
        self.draining = false;
        Ok(())
    }
    fn next_into(
        &mut self,
        src: &mut dyn Bytes,
        final_stream: bool,
        reuse: &mut Vec<u8>,
    ) -> Res<Option<Sample>> {
        if let Encoding::Pcm {
            rate,
            channels,
            bits,
            float,
        } = self.track.format()
        {
            let Some(f) = self.track.frames.get(self.index) else {
                return Ok(None);
            };
            self.index += 1;
            let data = self.track.packet(f, src)?;
            let pcm = audio::pcm(&data, *bits, *float)?;
            reuse.clear();
            reuse.reserve(pcm.len() * 2);
            for sample in pcm {
                reuse.extend_from_slice(&sample.to_le_bytes());
            }
            return Ok(Some(Sample {
                format: Format::Pcm {
                    rate: *rate,
                    channels: *channels,
                },
                pts_us: f.pts,
                duration_us: f.duration as i64,
                data: std::mem::take(reuse),
            }));
        }
        for _ in 0..128 {
            let c = self.codec.as_mut().ok_or(INVALID)?;
            if let Some(out) = c.receive_into(reuse)? {
                return Ok(Some(out));
            }
            let next = self.track.frames.get(self.index);
            if self.draining {
                let Some(f) = next else { return Ok(None) };
                if self.track.is_video() && !f.key {
                    return Err("Track changed without a random access point".into());
                }
                let description = f.description;
                self.codec = Self::decoder(&self.track, description)?;
                self.description = description;
                self.draining = false;
                continue;
            }
            match next {
                Some(f) if f.description == self.description => {
                    let data = self.track.packet(f, src)?;
                    c.submit(&data, f.pts, f.duration as i64, f.key)?;
                    self.index += 1;
                }
                Some(_) => {
                    // Delayed B-frames still belong to the previous decoder.
                    // Drain them before submitting the first packet at a new
                    // resolution. Never flush the audio clock on this boundary.
                    c.finish()?;
                    self.draining = true;
                }
                None if final_stream => {
                    c.finish()?;
                    self.draining = true;
                }
                None => {
                    // Open MSE stream waiting for more appended segments: keep
                    // the live decoder intact instead of draining/tearing down.
                    return Ok(None);
                }
            }
        }
        Err("No decoder progress".into())
    }
}

/// Keep a live decoder and its reorder queue across MSE appends and sliding-window
/// front `SourceBuffer.remove()` evictions.
fn refresh_stream(old: Option<&mut Stream>, track: &Track) -> bool {
    let Some(stream) = old else {
        return false;
    };
    if stream.draining && track.frames.len() != stream.track.frames.len() {
        return false;
    }
    let Some((new_index, new_desc)) =
        track.find_continuation(&stream.track, stream.index, stream.description)
    else {
        return false;
    };
    stream.track = track.clone();
    stream.index = new_index;
    stream.description = new_desc;
    true
}

struct ClockState {
    active: bool,
    pts_us: i64,
    measured_at: Instant,
    rate: f64,
    epoch: u64,
    audio_error: Option<String>,
    fatal_error: Option<String>,
}
struct AudioClock(Mutex<ClockState>);
impl AudioClock {
    fn new(epoch: u64) -> Self {
        Self(Mutex::new(ClockState {
            active: false,
            pts_us: 0,
            measured_at: Instant::now(),
            rate: 1.0,
            epoch,
            audio_error: None,
            fatal_error: None,
        }))
    }
    fn lock(&self) -> MutexGuard<'_, ClockState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn invalidate(&self, new_epoch: u64) {
        let mut s = self.lock();
        s.active = false;
        s.epoch = new_epoch;
    }
    fn publish(&self, pts_us: i64, rate: f64, epoch: u64) {
        let mut s = self.lock();
        if s.epoch == epoch {
            s.active = true;
            s.pts_us = pts_us;
            s.measured_at = Instant::now();
            s.rate = rate;
        }
    }
    fn set_inactive(&self) {
        self.lock().active = false;
    }
    fn set_audio_error(&self, err: Option<String>) {
        self.lock().audio_error = err;
    }
    fn set_fatal(&self, err: String) {
        let mut s = self.lock();
        s.active = false;
        s.fatal_error = Some(err);
    }
    fn now(&self, expected_epoch: u64) -> Option<i64> {
        let s = self.lock();
        if !s.active || s.epoch != expected_epoch {
            return None;
        }
        let dt = s.measured_at.elapsed().as_secs_f64().min(0.25);
        Some(s.pts_us.saturating_add((dt * 1e6 * s.rate).round() as i64))
    }
    fn audio_error(&self) -> Option<String> {
        self.lock().audio_error.clone()
    }
    fn fatal_error(&self) -> Option<String> {
        self.lock().fatal_error.clone()
    }
}

#[derive(Clone)]
struct AudioCommand {
    track_gen: u64,
    track: Option<Track>,
    source: Option<SourceHandle>,
    final_stream: bool,
    seek_epoch: u64,
    seek_target: i64,
    play: bool,
    waiting: bool,
    ended: bool,
    gain: f32,
    rate: f64,
    position_hint: i64,
}
impl Default for AudioCommand {
    fn default() -> Self {
        Self {
            track_gen: 0,
            track: None,
            source: None,
            final_stream: false,
            seek_epoch: 0,
            seek_target: 0,
            play: false,
            waiting: false,
            ended: false,
            gain: 0.0,
            rate: 1.0,
            position_hint: 0,
        }
    }
}

struct AudioShared {
    cmd: Mutex<AudioCommand>,
    clock: AudioClock,
    cancel: Cancel,
    video_wake: WakeSignal,
}

#[derive(Default)]
struct Sound {
    device: Option<(AudioOutput, u32, u16)>,
    queued: Vec<i16>,
    pcm_buf: Vec<u8>,
    at: usize,
    end: i64,
    started: bool,
    eof: bool,
    retry_after: Option<Instant>,
    consecutive_errors: u32,
}
impl Sound {
    fn reset(&mut self) {
        if let Some((output, _, _)) = &mut self.device
            && output.reset().is_err()
        {
            self.device = None;
        }
        self.queued.clear();
        self.at = 0;
        self.eof = false;
        self.started = false;
        self.end = 0;
    }
    fn allow_retry(&mut self) {
        self.retry_after = None;
        self.consecutive_errors = 0;
    }
    fn record_device_error(&mut self, err: ferrum_platform::media::AudioError, clock: &AudioClock) {
        self.device = None;
        clock.set_inactive();
        clock.set_audio_error(Some(err.message));
        self.consecutive_errors = self.consecutive_errors.saturating_add(1);
        let backoff_ms = if err.recoverable && self.consecutive_errors <= 8 {
            150 * u64::from(self.consecutive_errors.min(6))
        } else {
            2_000
        };
        self.retry_after = Some(Instant::now() + Duration::from_millis(backoff_ms));
    }
    fn position(&self, speed: f64) -> Option<(i64, i64)> {
        let (device, rate, channels) = self.device.as_ref()?;
        let dev_us = device.buffered_us().ok()?;
        let rem_samples = self.queued.len().saturating_sub(self.at);
        let rem_frames = rem_samples / usize::from(*channels);
        let rem_us = (rem_frames as i64 * 1_000_000) / i64::from(*rate);
        if dev_us == 0 && rem_frames == 0 {
            return None;
        }
        let total_us = dev_us.saturating_add(rem_us);
        let delta = (total_us as f64 * speed).round() as i64;
        Some((self.end.saturating_sub(delta), dev_us))
    }
    fn fill(
        &mut self,
        track: &mut Stream,
        src: &mut dyn Bytes,
        us: i64,
        gain: f32,
        rate_speed: f64,
        final_stream: bool,
        clock: &AudioClock,
    ) -> Res<()> {
        if gain <= 0.0 {
            return Ok(());
        }
        if let Some(until) = self.retry_after {
            if Instant::now() < until {
                return Ok(());
            }
            self.retry_after = None;
        }
        // Jump directly if the audio cursor fell far behind target playback time
        // instead of burning decode iterations discarding stale packets.
        if self.at >= self.queued.len()
            && !self.started
            && let Some(next_f) = track.track.frames.get(track.index)
            && next_f.end().saturating_add(150_000) < us
        {
            track.seek(us)?;
        }
        let mut skips = 0usize;
        let mut submits = 0usize;
        while submits < 32 && skips < 64 {
            if self.at < self.queued.len() {
                let Some((device, _, _)) = self.device.as_mut() else {
                    break;
                };
                match device.submit_scaled(&self.queued[self.at..], gain) {
                    Ok(0) => break,
                    Ok(n) => {
                        self.at += n;
                        submits += 1;
                        continue;
                    }
                    Err(err) => {
                        self.record_device_error(err, clock);
                        break;
                    }
                }
            }
            if self.eof {
                break;
            }
            let Some(packet) = track.next_into(src, final_stream, &mut self.pcm_buf)? else {
                if final_stream {
                    self.eof = true;
                }
                break;
            };
            let Format::Pcm { rate, channels } = packet.format else {
                self.pcm_buf = packet.data;
                return Err(INVALID.into());
            };
            let stride = channels as usize;
            let count = packet.data.len() / (stride * 2);
            if count == 0 {
                self.pcm_buf = packet.data;
                continue;
            }
            if count > rate as usize * 2 {
                self.pcm_buf = packet.data;
                return Err(LIMIT.into());
            }
            let pts = packet.pts_us;
            let end = pts.saturating_add((count as i64 * 1_000_000) / i64::from(rate));
            if (!self.started && end <= us) || (self.started && end <= self.end) {
                self.pcm_buf = packet.data;
                skips += 1;
                continue;
            }
            let gap = if self.started {
                pts.saturating_sub(self.end)
            } else {
                pts.saturating_sub(us)
            };
            if self
                .device
                .as_ref()
                .is_none_or(|(_, r, n)| *r != rate || *n != channels)
            {
                match AudioOutput::open(rate, channels) {
                    Ok(device) => {
                        self.device = Some((device, rate, channels));
                        self.consecutive_errors = 0;
                        self.retry_after = None;
                        clock.set_audio_error(None);
                    }
                    Err(err) => {
                        self.pcm_buf = packet.data;
                        self.record_device_error(err, clock);
                        return Ok(());
                    }
                }
            }
            self.queued.clear();
            self.at = 0;
            // Fill brief discontinuities without injecting multi-second dead silence.
            if gap > 2_000 && gap < 250_000 {
                let zeros = (gap as f64 * rate as f64 / (1e6 * rate_speed)) as usize;
                self.queued.resize(zeros * stride, 0);
            }
            let trim_anchor = if self.started { self.end } else { us };
            let start = (trim_anchor.saturating_sub(pts).max(0) as f64 * rate as f64 / 1e6)
                .min(count as f64);
            if (rate_speed - 1.0).abs() < 1e-6 {
                let start_idx = (start.floor() as usize).min(count);
                let byte_start = start_idx * stride * 2;
                let samples_needed = (count - start_idx) * stride;
                self.queued.reserve(samples_needed);
                for chunk in packet.data[byte_start..].chunks_exact(2) {
                    self.queued.push(i16::from_le_bytes([chunk[0], chunk[1]]));
                }
            } else {
                let read = |i: usize, ch: usize| {
                    let at = 2 * (i * stride + ch);
                    i16::from_le_bytes([packet.data[at], packet.data[at + 1]]) as f32
                };
                let mut frame = start;
                while frame < count as f64 {
                    let i = frame as usize;
                    let next = (i + 1).min(count - 1);
                    let weight = (frame - i as f64) as f32;
                    for ch in 0..stride {
                        let a = read(i, ch);
                        let b = read(next, ch);
                        self.queued
                            .push((a + (b - a) * weight).round().clamp(-32768.0, 32767.0) as i16);
                    }
                    frame += rate_speed;
                }
            }
            self.pcm_buf = packet.data;
            self.end = if self.started { self.end.max(end) } else { end };
            self.started = true;
        }
        Ok(())
    }
}

fn run_audio_worker(shared: Arc<AudioShared>, waiter: Waiter, initial_epoch: u64) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        audio_loop(&shared, &waiter, initial_epoch)
    }))
    .unwrap_or_else(|_| Err("Audio worker failed".into()));
    if let Err(err) = result {
        shared.clock.set_fatal(err);
        shared.video_wake.wake();
    }
}

fn audio_loop(shared: &AudioShared, waiter: &Waiter, initial_epoch: u64) -> Res<()> {
    let mut stream: Option<Stream> = None;
    let mut pending_track: Option<Track> = None;
    let mut source: Option<SourceHandle> = None;
    let mut sound = Sound::default();
    let mut last_track_gen = 0u64;
    let mut last_seek_epoch = initial_epoch;
    let mut last_rate = 1.0f64;
    let mut was_feeding = false;

    loop {
        if shared.cancel.check().is_err() {
            sound.reset();
            return Ok(());
        }
        let cmd = shared.cmd.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let will_feed = cmd.play && !cmd.waiting && !cmd.ended && cmd.gain > 0.0;

        if cmd.track_gen != last_track_gen {
            last_track_gen = cmd.track_gen;
            source = cmd.source;
            match cmd.track {
                Some(track) => {
                    if stream.is_none() {
                        // Open once immediately to validate audio codec support early.
                        stream = Some(Stream::open(track)?);
                        pending_track = None;
                        if let Some(s) = &mut stream
                            && cmd.position_hint > 0
                        {
                            s.seek(cmd.position_hint)?;
                        }
                        sound.reset();
                        shared.clock.set_inactive();
                    } else if refresh_stream(stream.as_mut(), &track) {
                        pending_track = None;
                    } else if !will_feed {
                        // Avoid reopening the OS audio MFT on every muted MSE eviction;
                        // apply the latest track once audible playback actually resumes.
                        pending_track = Some(track);
                        sound.reset();
                        shared.clock.set_inactive();
                    } else {
                        stream = Some(Stream::open(track)?);
                        pending_track = None;
                        if let Some(s) = &mut stream
                            && cmd.position_hint > 0
                        {
                            s.seek(cmd.position_hint)?;
                        }
                        sound.reset();
                        shared.clock.set_inactive();
                    }
                    // New segments may have arrived after tail wait.
                    sound.eof = false;
                }
                None => {
                    stream = None;
                    pending_track = None;
                    sound.reset();
                    shared.clock.set_inactive();
                }
            }
        }

        let seek_changed = cmd.seek_epoch != last_seek_epoch;
        if seek_changed {
            last_seek_epoch = cmd.seek_epoch;
            sound.reset();
            sound.allow_retry();
            shared.clock.set_inactive();
            if let Some(track) = pending_track.take() {
                stream = Some(Stream::open(track)?);
            }
            if let Some(s) = &mut stream {
                s.seek(cmd.seek_target)?;
            }
            was_feeding = false;
        }

        let should_feed = will_feed && (stream.is_some() || pending_track.is_some());

        if !should_feed {
            if was_feeding {
                sound.reset();
                shared.clock.set_inactive();
                was_feeding = false;
            }
            last_rate = cmd.rate;
            waiter.wait(None);
            continue;
        }

        if let Some(track) = pending_track.take() {
            stream = Some(Stream::open(track)?);
            was_feeding = false;
        }

        let rate_changed = (cmd.rate - last_rate).abs() > 1e-6;
        if seek_changed {
            last_rate = cmd.rate;
            was_feeding = true;
        } else if !was_feeding || rate_changed {
            sound.reset();
            sound.allow_retry();
            shared.clock.set_inactive();
            if let Some(s) = &mut stream {
                s.seek(cmd.position_hint)?;
            }
            last_rate = cmd.rate;
            was_feeding = true;
        }

        let anchor_us = if seek_changed {
            cmd.seek_target
        } else {
            cmd.position_hint
        };
        if let (Some(track), Some(src)) = (&mut stream, &mut source) {
            sound.fill(
                track,
                src,
                anchor_us,
                cmd.gain,
                cmd.rate,
                cmd.final_stream,
                &shared.clock,
            )?;
        }

        let sleep = if let Some((pts, dev_us)) = sound.position(cmd.rate) {
            shared.clock.publish(pts, cmd.rate, last_seek_epoch);
            let wait_us = (dev_us / 4).clamp(4_000, 14_000) as u64;
            Duration::from_micros(wait_us)
        } else {
            shared.clock.set_inactive();
            Duration::from_millis(8)
        };
        waiter.wait(Some(sleep));
    }
}

struct AudioHandle {
    shared: Arc<AudioShared>,
    wake: WakeSignal,
    thread: Option<JoinHandle<()>>,
}
impl AudioHandle {
    fn spawn(
        cancel: Cancel,
        video_wake: WakeSignal,
        wake: WakeSignal,
        waiter: Waiter,
        initial_epoch: u64,
    ) -> Res<Self> {
        let mut initial_cmd = AudioCommand::default();
        initial_cmd.seek_epoch = initial_epoch;
        let shared = Arc::new(AudioShared {
            cmd: Mutex::new(initial_cmd),
            clock: AudioClock::new(initial_epoch),
            cancel,
            video_wake,
        });
        let worker_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("ferrum-audio".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(move || run_audio_worker(worker_shared, waiter, initial_epoch))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            shared,
            wake,
            thread: Some(thread),
        })
    }
    fn update(&self, f: impl FnOnce(&mut AudioCommand)) {
        let mut cmd = self.shared.cmd.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut cmd);
        drop(cmd);
        self.wake.wake();
    }
}
impl Drop for AudioHandle {
    fn drop(&mut self) {
        self.shared.cancel.stop();
        self.wake.wake();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

struct Video {
    stream: Stream,
    queue: VecDeque<Sample>,
    pool: Vec<Arc<[u8]>>,
    nv12_arc_pool: Vec<Arc<[u8]>>,
    nv12_pool: Vec<Vec<u8>>,
    ended: bool,
    player_id: u64,
    seq: u64,
}
impl Video {
    fn new(stream: Stream, player_id: u64) -> Self {
        Self {
            stream,
            queue: VecDeque::with_capacity(LOOKAHEAD_FRAMES + 1),
            pool: Vec::with_capacity(RGBA_POOL_SLOTS),
            nv12_arc_pool: Vec::with_capacity(RGBA_POOL_SLOTS),
            nv12_pool: Vec::with_capacity(LOOKAHEAD_FRAMES + 1),
            ended: false,
            player_id,
            seq: 0,
        }
    }
    fn take_nv12_buf(&mut self) -> Vec<u8> {
        self.nv12_pool.pop().unwrap_or_default()
    }
    fn recycle_nv12_buf(&mut self, mut buf: Vec<u8>) {
        if self.nv12_pool.len() <= LOOKAHEAD_FRAMES && buf.capacity() <= 16 * 1024 * 1024 {
            buf.clear();
            self.nv12_pool.push(buf);
        }
    }
    fn clear_queue(&mut self) {
        while let Some(s) = self.queue.pop_front() {
            self.recycle_nv12_buf(s.data);
        }
    }
    fn seek(&mut self, position: i64) -> Res<()> {
        self.stream.seek(position)?;
        self.clear_queue();
        self.ended = false;
        Ok(())
    }
    fn convert_pooled(&mut self, sample: &Sample) -> Res<(u32, u32, Arc<[u8]>)> {
        let Format::Nv12 { width, height, .. } = sample.format else {
            return Err(INVALID.into());
        };
        let needed = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or(LIMIT)?;
        // Reuse an unreferenced buffer of the exact frame byte size (zero VirtualAlloc).
        if let Some(slot) = self
            .pool
            .iter_mut()
            .find(|buf| buf.len() == needed && Arc::strong_count(buf) == 1)
            && let Some(slice) = Arc::get_mut(slot)
        {
            sample.rgba_into_slice(slice)?;
            return Ok((width, height, Arc::clone(slot)));
        }
        // Evict stale differently-sized unreferenced buffers on ABR resolution switches.
        self.pool
            .retain(|buf| buf.len() == needed || Arc::strong_count(buf) > 1);
        let mut vec = Vec::new();
        sample.rgba_into(&mut vec)?;
        let arc: Arc<[u8]> = Arc::from(vec);
        if self.pool.len() < RGBA_POOL_SLOTS {
            self.pool.push(Arc::clone(&arc));
        }
        Ok((width, height, arc))
    }
    fn package_nv12(&mut self, sample: &Sample, serial: u64) -> Res<(u32, u32, Nv12Frame)> {
        let Format::Nv12 {
            width,
            height,
            pitch,
            rows,
            bt709,
            full,
        } = sample.format
        else {
            return Err(INVALID.into());
        };
        let uv_offset = (pitch as usize)
            .checked_mul(rows as usize)
            .ok_or(LIMIT)?;
        let needed = uv_offset
            .checked_add(uv_offset / 2)
            .ok_or(LIMIT)?;
        if sample.data.len() < needed || width == 0 || height == 0 {
            return Err(INVALID.into());
        }
        let data = if let Some(slot) = self
            .nv12_arc_pool
            .iter_mut()
            .find(|buf| buf.len() == needed && Arc::strong_count(buf) == 1)
            && let Some(slice) = Arc::get_mut(slot)
        {
            slice.copy_from_slice(&sample.data[..needed]);
            Arc::clone(slot)
        } else {
            self.nv12_arc_pool
                .retain(|buf| buf.len() == needed || Arc::strong_count(buf) > 1);
            let arc: Arc<[u8]> = Arc::from(&sample.data[..needed]);
            if self.nv12_arc_pool.len() < RGBA_POOL_SLOTS {
                self.nv12_arc_pool.push(Arc::clone(&arc));
            }
            arc
        };
        Ok((
            width,
            height,
            Nv12Frame {
                width,
                height,
                stride_y: pitch,
                stride_uv: pitch,
                uv_offset,
                bt709,
                full_range: full,
                serial,
                data,
            },
        ))
    }
    fn maybe_skip_to_keyframe(
        &mut self,
        snap: &mut Snapshot,
        rate: f64,
    ) -> Res<()> {
        if rate > 2.0 {
            return Ok(());
        }
        let behind_pts = self
            .queue
            .back()
            .map(|s| s.pts_us)
            .or_else(|| self.stream.track.frames.get(self.stream.index).map(|f| f.pts));
        let Some(cur_pts) = behind_pts else {
            return Ok(());
        };
        if snap.position.saturating_sub(cur_pts) < KEYFRAME_SKIP_THRESHOLD_US {
            return Ok(());
        }
        let frames = &self.stream.track.frames;
        let start = self.stream.index;
        if start >= frames.len() {
            return Ok(());
        }
        // Find the latest keyframe <= snap.position without crossing a representation change.
        let mut best = None;
        for (i, f) in frames.iter().enumerate().skip(start) {
            if f.description != self.stream.description {
                break;
            }
            if f.pts > snap.position {
                break;
            }
            if f.key && i > start {
                best = Some(i);
            }
        }
        if let Some(key_idx) = best {
            let skipped = self.queue.len() as u64 + (key_idx - start) as u64;
            snap.decoded = snap.decoded.saturating_add(skipped);
            snap.dropped = snap.dropped.saturating_add(skipped);
            self.clear_queue();
            self.stream.jump_to_frame(key_idx)?;
        }
        Ok(())
    }
    fn predecode_one(
        &mut self,
        source: &mut dyn Bytes,
        final_stream: bool,
        snap: &mut Snapshot,
        cancel: &Cancel,
    ) -> Res<()> {
        if self.ended || self.queue.len() >= LOOKAHEAD_FRAMES {
            return Ok(());
        }
        cancel.check()?;
        let mut buf = self.take_nv12_buf();
        match self.stream.next_into(source, final_stream, &mut buf)? {
            Some(sample) => {
                snap.decoded += 1;
                self.queue.push_back(sample);
            }
            None => {
                self.recycle_nv12_buf(buf);
                if final_stream {
                    self.ended = true;
                }
            }
        }
        Ok(())
    }
    fn update(
        &mut self,
        source: &mut dyn Bytes,
        snap: &mut Snapshot,
        first: bool,
        unbounded: bool,
        final_stream: bool,
        rate: f64,
        gpu_nv12_only: bool,
        cancel: &Cancel,
    ) -> Res<()> {
        if !first && !unbounded {
            self.maybe_skip_to_keyframe(snap, rate)?;
        }
        let mut due: Option<Sample> = None;
        let mut decoded = 0usize;
        let started = Instant::now();
        while !self.ended {
            cancel.check()?;
            if self.queue.is_empty() {
                let mut buf = self.take_nv12_buf();
                match self.stream.next_into(source, final_stream, &mut buf)? {
                    Some(sample) => {
                        snap.decoded += 1;
                        self.queue.push_back(sample);
                    }
                    None => {
                        self.recycle_nv12_buf(buf);
                        if final_stream {
                            self.ended = true;
                        }
                        break;
                    }
                }
            }
            let Some(sample) = self.queue.front() else {
                break;
            };
            if sample.pts_us > snap.position + 1000 && (!first || due.is_some()) {
                break;
            }
            if let Some(prev_due) = due.take() {
                if !first {
                    snap.dropped += 1;
                }
                self.recycle_nv12_buf(prev_due.data);
            }
            due = self.queue.pop_front();
            decoded += 1;
            if !unbounded {
                if !first
                    && (decoded >= MAX_NORMAL_DECODES_PER_TICK
                        || (due.is_some() && started.elapsed() >= Duration::from_millis(35)))
                {
                    break;
                }
                if first && due.is_some() && decoded >= 240 {
                    break;
                }
            }
        }
        if let Some(sample) = due {
            let pts = sample.pts_us;
            self.seq = (self.seq.wrapping_add(1) & 0x00FF_FFFF_FFFF).max(1);
            let serial = (self.player_id << 40) | self.seq;
            let (width, height, rgba, nv12) = if gpu_nv12_only {
                let (w, h, frame) = self.package_nv12(&sample, serial)?;
                (w, h, Arc::default(), Some(frame))
            } else {
                let (w, h, rgba) = self.convert_pooled(&sample)?;
                (w, h, rgba, None)
            };
            self.recycle_nv12_buf(sample.data);
            snap.picture = Some(Picture {
                pts,
                width,
                height,
                rgba,
                nv12,
                serial,
            });
        }
        Ok(())
    }
    fn next_pts(&self) -> Option<i64> {
        self.queue.front().map(|s| s.pts_us)
    }
}

fn buffered(track: &Track, cursor: usize, source: &dyn Bytes, position: i64) -> Vec<(i64, i64)> {
    if source.buffered(0, source.size()) {
        return vec![(0, track.duration)];
    }
    let mut ranges: Vec<(i64, i64)> = Vec::new();
    let base = cursor.saturating_sub(2048);
    for frame in track.frames.iter().skip(base).take(6144) {
        if !source.buffered(frame.offset, frame.offset + frame.size as u64) {
            continue;
        }
        let pts = frame.pts.max(0);
        if let Some(last) = ranges.last_mut()
            && last.1 + 100_000 >= pts
        {
            last.0 = last.0.min(pts);
            last.1 = last.1.max(frame.end());
        } else if ranges.len() < 32 {
            ranges.push((pts, frame.end()));
        }
        if pts > position + 120_000_000 {
            break;
        }
    }
    ranges
}

fn refresh_video(movie: &Movie, video: &mut Option<Video>, player_id: u64) -> Res<bool> {
    if let Some(track) = movie.tracks.iter().find(|t| t.is_video()) {
        if let Some(v) = video.as_mut() {
            if refresh_stream(Some(&mut v.stream), track) {
                v.ended = false;
                return Ok(false);
            }
        }
        let prev_seq = video.as_ref().map_or(0, |v| v.seq);
        let mut next = Video::new(Stream::open(track.clone())?, player_id);
        next.seq = prev_seq;
        *video = Some(next);
        Ok(true)
    } else {
        Ok(video.take().is_some())
    }
}

fn track_fingerprint(track: Option<&Track>) -> Option<(usize, i64, Option<(u64, i64, u32)>, Option<(u64, i64, u32)>)> {
    let t = track?;
    Some((
        t.frames.len(),
        t.duration,
        t.frames.first().map(|f| (f.offset, f.pts, f.size)),
        t.frames.last().map(|f| (f.offset, f.pts, f.size)),
    ))
}

fn run(source: Source, state: &State, video_waiter: Waiter, audio_waiter: Waiter) -> Res<()> {
    let mut feed = None;
    let mut revision = 0;
    let mut source = match source {
        Source::Memory(data) => SourceHandle::Memory(data),
        Source::Network(pair) => {
            let (client, req) = *pair;
            SourceHandle::Network(Arc::new(Mutex::new(Remote::open(
                client,
                req,
                state.cancel.clone(),
            )?)))
        }
        Source::Segmented(f) => {
            f.register_waker(state.video_wake.clone());
            f.register_waker(state.audio_wake.clone());
            feed = Some(f);
            SourceHandle::Segmented(segments::View::default())
        }
    };
    state.cancel.check()?;

    let player_id = next_player_id();
    let mut video: Option<Video> = None;
    let mut audio_track: Option<Track> = None;
    let mut audio_worker: Option<AudioHandle> = None;
    let mut audio_waiter = Some(audio_waiter);
    let mut audio_track_gen = 0u64;
    let mut duration = 0i64;
    let mut final_stream = feed.is_none();

    if final_stream {
        let movie = Movie::open(&mut source)?;
        state.cancel.check()?;
        refresh_video(&movie, &mut video, player_id)?;
        audio_track = movie.tracks.iter().find(|t| !t.is_video()).cloned();
        duration = video
            .as_ref()
            .map_or(0, |v| v.stream.track.duration)
            .max(audio_track.as_ref().map_or(0, |a| a.duration));
        if duration <= 0 {
            return Err("Media has no duration".into());
        }
        if audio_track.is_some() {
            audio_track_gen = 1;
            let worker = AudioHandle::spawn(
                state.cancel.clone(),
                state.video_wake.clone(),
                state.audio_wake.clone(),
                audio_waiter.take().unwrap(),
                0,
            )?;
            worker.update(|cmd| {
                cmd.track_gen = audio_track_gen;
                cmd.track = audio_track.clone();
                cmd.source = Some(source.clone());
                cmd.final_stream = true;
            });
            audio_worker = Some(worker);
        }
    }

    let mut snap = Snapshot {
        duration,
        ..Default::default()
    };
    let mut prev = state.lock().controls;
    let mut seek_epoch = 0u64;
    let mut then = Instant::now();
    let mut last_buffer = None;
    let mut last_notified = (0u64, false, false, false, false);
    let mut last_direct_serial = 0u64;
    let snap_sig = |s: &Snapshot| {
        (
            s.picture.as_ref().map_or(0, |p| p.serial),
            s.ready,
            s.waiting,
            s.ended,
            s.seeking,
        )
    };

    loop {
        state.cancel.check()?;
        if let Some(worker) = &audio_worker {
            if let Some(fatal) = worker.shared.clock.fatal_error() {
                return Err(fatal);
            }
            snap.audio_error = worker.shared.clock.audio_error();
        }

        let mut video_reload = false;
        let mut audio_updated = false;
        if let Some(feed) = &feed
            && let Some(view) = feed.observe(&mut revision)
        {
            video_reload = refresh_video(view.movie(), &mut video, player_id)?;
            let next_audio_ref = view.movie().tracks.iter().find(|t| !t.is_video());
            audio_updated = track_fingerprint(next_audio_ref) != track_fingerprint(audio_track.as_ref());
            if audio_updated {
                audio_track = next_audio_ref.cloned();
            }
            final_stream = view.ended;
            duration = view.duration;
            snap.duration = duration;
            snap.buffered = view.ranges.to_vec();
            if final_stream && video.is_none() && audio_track.is_none() {
                return Err("Ended stream has no samples".into());
            }
            source = SourceHandle::Segmented(view);
            if audio_updated && audio_worker.is_none() && audio_track.is_some() {
                if let Some(w) = audio_waiter.take() {
                    audio_worker = Some(AudioHandle::spawn(
                        state.cancel.clone(),
                        state.video_wake.clone(),
                        state.audio_wake.clone(),
                        w,
                        seek_epoch,
                    )?);
                }
            }
            if audio_updated {
                audio_track_gen = audio_track_gen.wrapping_add(1).max(1);
            }
        }

        let c = {
            let mut guard = state.lock();
            let c = guard.controls;
            guard.controls.seek = None;
            c
        };
        let seeking = c.seek.is_some();
        let was_seeking = snap.seeking;
        let was_waiting = snap.waiting;

        if let Some(target) = c.seek {
            snap.position = if final_stream {
                target.clamp(0, duration)
            } else {
                target.max(0)
            };
            snap.ended = false;
        }
        if final_stream {
            snap.position = snap.position.min(duration);
        }

        let now = Instant::now();
        if c.play && snap.running && !seeking && !was_waiting && !video_reload {
            let elapsed = now.duration_since(then).as_secs_f64().min(0.15);
            let wall_clock = snap.position + (elapsed * 1e6 * c.rate) as i64;
            let pts = audio_worker
                .as_ref()
                .and_then(|w| w.shared.clock.now(seek_epoch))
                .filter(|p| p.abs_diff(wall_clock) < 500_000)
                .unwrap_or(wall_clock);
            let end = if feed.is_some() {
                snap.buffered
                    .iter()
                    .find(|&&(a, b)| a <= snap.position + 100_000 && snap.position < b)
                    .map_or(snap.position, |&(_, end)| end.min(duration))
            } else {
                duration
            };
            snap.position = pts.clamp(snap.position, end.max(snap.position));
        }
        then = now;

        let waiting = feed.is_some()
            && !(final_stream && snap.position >= duration)
            && !snap
                .buffered
                .iter()
                .any(|&(a, b)| a <= snap.position + 100_000 && snap.position < b);

        if waiting {
            snap.waiting = true;
            snap.running = false;
            snap.seeking |= seeking;
            if let Some(worker) = &audio_worker {
                worker.update(|cmd| {
                    if audio_updated {
                        cmd.track_gen = audio_track_gen;
                        cmd.track = audio_track.clone();
                        cmd.source = Some(source.clone());
                    }
                    cmd.final_stream = final_stream;
                    cmd.waiting = true;
                    cmd.play = c.play;
                    cmd.gain = c.gain;
                    cmd.rate = c.rate;
                    cmd.position_hint = snap.position;
                });
            }
            {
                let mut guard = state.lock();
                if guard.controls.seek.is_some() || guard.controls.play != c.play {
                    continue;
                }
                guard.status = snap.clone();
            }
            let sig = snap_sig(&snap);
            if sig != last_notified {
                last_notified = sig;
                state.notify_frame();
            }
            video_waiter.wait(None);
            continue;
        }

        let effective_seeking = seeking || (was_waiting && was_seeking);
        let cursor_ahead = was_waiting
            && video.as_ref().is_some_and(|v| {
                v.queue.is_empty()
                    && v.stream
                        .track
                        .frames
                        .get(v.stream.index)
                        .is_some_and(|f| f.pts > snap.position + 150_000)
            });
        let need_video_seek =
            effective_seeking || cursor_ahead || (video_reload && (snap.ready || snap.position > 0));
        let need_first_frame = !snap.ready || need_video_seek;
        if need_video_seek {
            if let Some(v) = &mut video {
                v.seek(snap.position)?;
            }
        }

        // Bump audio epoch ONLY on true discontinuities (explicit seek or recovery from waiting),
        // NEVER on video-only MSE appends, evictions, or volume changes.
        if effective_seeking || was_waiting {
            seek_epoch = seek_epoch.wrapping_add(1);
            if let Some(worker) = &audio_worker {
                worker.shared.clock.invalidate(seek_epoch);
            }
        }

        snap.seeking = false;
        snap.waiting = false;
        snap.ended = final_stream && c.play && snap.position >= duration;
        snap.running = c.play && !snap.ended;

        // Publish controls to the dedicated audio worker BEFORE video decoding so
        // audio starts/continues immediately with zero video-decode latency.
        if let Some(worker) = &audio_worker {
            let sync_audio = audio_updated
                || effective_seeking
                || was_waiting
                || prev != c
                || !snap.ready
                || snap.ended;
            if sync_audio {
                worker.update(|cmd| {
                    if audio_updated {
                        cmd.track_gen = audio_track_gen;
                        cmd.track = audio_track.clone();
                        cmd.source = Some(source.clone());
                    }
                    cmd.final_stream = final_stream;
                    cmd.seek_epoch = seek_epoch;
                    cmd.seek_target = snap.position;
                    cmd.play = c.play;
                    cmd.waiting = false;
                    cmd.ended = snap.ended;
                    cmd.gain = c.gain;
                    cmd.rate = c.rate;
                    cmd.position_hint = snap.position;
                });
            } else {
                // Keep position_hint fresh for instant unmute without waking/resetting WASAPI.
                if let Ok(mut cmd) = worker.shared.cmd.try_lock() {
                    cmd.position_hint = snap.position;
                    cmd.final_stream = final_stream;
                }
            }
        }

        let unbounded = effective_seeking || snap.ended;
        let gpu_nv12_only = state.gpu_nv12_mode.load(Ordering::Acquire);
        if let Some(v) = &mut video {
            v.update(
                &mut source,
                &mut snap,
                need_first_frame,
                unbounded,
                final_stream,
                c.rate,
                gpu_nv12_only,
                &state.cancel,
            )?;
        }

        if feed.is_none()
            && (need_first_frame
                || last_buffer.is_none_or(|t| now.duration_since(t) >= Duration::from_millis(250)))
        {
            if let Some(v) = &video {
                snap.buffered = buffered(&v.stream.track, v.stream.index, &source, snap.position);
            } else if let Some(a) = &audio_track {
                snap.buffered = buffered(a, 0, &source, snap.position);
            }
            if source.buffered(0, source.size()) {
                snap.buffered = vec![(0, duration)];
            }
            last_buffer = Some(now);
        }

        snap.origin_tainted |= source.tainted();
        snap.ready = true;
        if let Some(worker) = &audio_worker {
            snap.audio_error = worker.shared.clock.audio_error();
        }
        if need_first_frame || was_waiting || prev.play != c.play {
            then = Instant::now();
        }
        prev = c;
        {
            let mut guard = state.lock();
            if guard.controls.seek.is_some() || guard.controls.play != c.play {
                continue;
            }
            guard.status = snap.clone();
            if snap.ended {
                guard.controls.play = false;
            }
        }
        let sig = snap_sig(&snap);
        state.frame_serial.store(sig.0, Ordering::Release);
        if let Some(pic) = snap.picture.as_ref()
            && let Some(nv12) = pic.nv12.as_ref()
            && nv12.serial != last_direct_serial
        {
            last_direct_serial = nv12.serial;
            #[cfg(target_os = "windows")]
            ferrum_platform::d3d11::dispatch_direct_nv12(nv12);
        }
        if sig != last_notified {
            last_notified = sig;
            state.notify_frame();
        }

        if !snap.running {
            video_waiter.wait(None);
            continue;
        }

        // Pre-decode one lookahead frame during idle budget so the next frame is
        // ready before its presentation deadline arrives.
        if let Some(v) = &mut video
            && !v.ended
            && v.queue.len() < LOOKAHEAD_FRAMES
        {
            let spare_us = v
                .next_pts()
                .map_or(10_000, |pts| pts.saturating_sub(snap.position));
            if v.queue.is_empty() || spare_us > 4_000 {
                v.predecode_one(&mut source, final_stream, &mut snap, &state.cancel)?;
                if let Ok(mut guard) = state.shared.try_lock() {
                    guard.status.decoded = snap.decoded;
                }
            }
        }

        let wait_dur = if let Some(next_pts) = video.as_ref().and_then(Video::next_pts) {
            let live_pos = audio_worker
                .as_ref()
                .and_then(|w| w.shared.clock.now(seek_epoch))
                .unwrap_or_else(|| {
                    snap.position
                        + (then.elapsed().as_secs_f64() * 1e6 * c.rate).round() as i64
                });
            let rem_media_us = next_pts.saturating_sub(live_pos);
            if rem_media_us <= 1_000 {
                Duration::ZERO
            } else {
                let rem_wall_us = ((rem_media_us as f64) / c.rate).round() as u64;
                Duration::from_micros(rem_wall_us.clamp(1_000, 14_000))
            }
        } else {
            Duration::from_millis(8)
        };
        if !wait_dur.is_zero() {
            video_waiter.wait(Some(wait_dur));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_to_rgba_lazily_converts_nv12_and_matches_sample_rgba() {
        let (w, h, stride) = (4u32, 4u32, 16u32);
        let y_bytes = (stride * h) as usize;
        let uv_bytes = (stride * (h / 2)) as usize;
        let mut buf = vec![0u8; y_bytes + uv_bytes];
        for row in 0..h as usize {
            for col in 0..w as usize {
                buf[row * stride as usize + col] = 40 + ((row * 4 + col) as u8) * 10;
            }
        }
        for row in 0..(h / 2) as usize {
            for col in 0..(w / 2) as usize {
                let off = y_bytes + row * stride as usize + col * 2;
                buf[off] = 96;
                buf[off + 1] = 180;
            }
        }
        let sample = Sample {
            format: Format::Nv12 {
                width: w,
                height: h,
                pitch: stride,
                rows: h,
                bt709: true,
                full: false,
            },
            pts_us: 33_333,
            duration_us: 33_333,
            data: buf.clone(),
        };
        let expected = sample.rgba().expect("sample nv12->rgba");
        let pic = Picture {
            pts: 33_333,
            width: w,
            height: h,
            rgba: Arc::default(),
            nv12: Some(Nv12Frame {
                width: w,
                height: h,
                stride_y: stride,
                stride_uv: stride,
                uv_offset: y_bytes,
                bt709: true,
                full_range: false,
                serial: 42,
                data: Arc::from(buf),
            }),
            serial: 42,
        };
        let lazy = pic.to_rgba().expect("lazy nv12->rgba");
        assert_eq!(&*lazy, &expected[..]);

        let cached_pic = Picture {
            rgba: Arc::clone(&lazy),
            nv12: None,
            ..pic
        };
        let reused = cached_pic.to_rgba().expect("cached rgba");
        assert!(Arc::ptr_eq(&lazy, &reused));
    }
}
