use super::*;
mod motion;
use ferrum_platform::shm::{ShmWorkerRegion, align_up};
use std::io::{StdinLock, Stdout};
use std::sync::{
    Condvar, Weak,
    atomic::AtomicU64,
    mpsc::{self, SyncSender},
};

#[derive(Default)]
struct SlotRing {
    shm_id: u32,
    region: Option<ShmWorkerRegion>,
    leased_mask: u8,
    slot_synced_gen: [u64; 8],
    slot_dims: [(u32, u32); 8],
}

impl SlotRing {
    fn attach(&mut self, attach: ShmAttach) {
        // SAFETY: `attach.handle` was freshly duplicated into this process by the broker.
        match unsafe {
            ShmWorkerRegion::from_duplicated_handle(
                attach.handle,
                attach.slot_bytes as usize,
                attach.slot_count as usize,
            )
        } {
            Ok(region) => {
                self.shm_id = attach.shm_id;
                self.region = Some(region);
                self.leased_mask = 0;
                self.slot_synced_gen = [0; 8];
                self.slot_dims = [(0, 0); 8];
            }
            Err(_) => {
                // Handle already closed on error; stay on existing mapping or pipe fallback.
            }
        }
    }

    fn release(&mut self, shm_id: u32, slot: u8) {
        if self.shm_id == shm_id && (slot as usize) < 8 {
            self.leased_mask &= !(1u8 << slot);
        }
    }

    fn free_slot(&self, needed_bytes: usize) -> Option<usize> {
        let region = self.region.as_ref()?;
        if needed_bytes == 0 || needed_bytes > region.slot_bytes() {
            return None;
        }
        let count = region.slot_count().min(8);
        (0..count).find(|&i| (self.leased_mask & (1u8 << i)) == 0)
    }

    fn fits(&self, needed_bytes: usize) -> bool {
        self.region
            .as_ref()
            .is_some_and(|r| needed_bytes > 0 && needed_bytes <= r.slot_bytes())
    }
}

#[derive(Default)]
struct ShmPoolState {
    frames: SlotRing,
    videos: SlotRing,
    closed: bool,
}

struct ShmPools {
    state: Mutex<ShmPoolState>,
    wake: Condvar,
}

enum VideoWrite {
    Shared(ShmVideoRef),
    Inline(u32),
    Busy,
    Unavailable,
}

impl ShmPools {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::default(),
            wake: Condvar::new(),
        })
    }

    fn attach(&self, attach: ShmAttach) {
        let mut s = lock(&self.state);
        match attach.kind {
            SHM_KIND_FRAME => s.frames.attach(attach),
            SHM_KIND_VIDEO => s.videos.attach(attach),
            _ => {
                // Close unrecognized handle cleanly if any.
                let _ = unsafe { ShmWorkerRegion::from_duplicated_handle(attach.handle, 0, 0) };
            }
        }
        self.wake.notify_all();
    }

    fn release(&self, rel: ShmRelease) {
        let mut s = lock(&self.state);
        match rel.kind {
            SHM_KIND_FRAME => s.frames.release(rel.shm_id, rel.slot),
            SHM_KIND_VIDEO => s.videos.release(rel.shm_id, rel.slot),
            _ => {}
        }
        self.wake.notify_all();
    }

    fn close(&self) {
        let mut s = lock(&self.state);
        s.closed = true;
        self.wake.notify_all();
    }

    /// Writes `frame` into a free Frame SHM slot (waiting up to 4 ms if all 3 slots
    /// are temporarily leased to the broker), returning `Some(ShmFrameRef)` on success.
    /// For incremental scroll-blit / localized-damage frames (`frame.base_seq > 0`),
    /// writes ONLY `frame.dirty_spans` instead of copying 100% of `frame.w * frame.h`.
    fn write_frame(&self, frame: &Frame) -> Option<ShmFrameRef> {
        let byte_len = (frame.w as usize)
            .checked_mul(frame.h as usize)?
            .checked_mul(4)?;
        let mut s = lock(&self.state);
        if !s.frames.fits(byte_len) {
            return None;
        }
        let slot = match s.frames.free_slot(byte_len) {
            Some(i) => i,
            None => {
                let (guard, _) = self
                    .wake
                    .wait_timeout(s, Duration::from_millis(4))
                    .unwrap_or_else(|e| e.into_inner());
                s = guard;
                if s.closed {
                    return None;
                }
                s.frames.free_slot(byte_len)?
            }
        };

        let is_incremental = frame.base_seq > 0
            && frame.seq > frame.base_seq
            && (frame.scroll_shift.is_some()
                || frame.dirty_spans.as_slice() != [(0, frame.h)]);

        let region = s.frames.region.as_mut()?;
        if is_incremental {
            if frame.dirty_spans.is_empty() {
                if !region.write_bgra_rows(slot, frame.pixels_slice(), frame.w, frame.h, 0, 0) {
                    return None;
                }
            } else {
                for &(y0, y1) in &frame.dirty_spans {
                    if !region.write_bgra_rows(
                        slot,
                        frame.pixels_slice(),
                        frame.w,
                        frame.h,
                        y0,
                        y1,
                    ) {
                        return None;
                    }
                }
            }
        } else if !region.write_bgra_rows(
            slot,
            frame.pixels_slice(),
            frame.w,
            frame.h,
            0,
            frame.h,
        ) {
            return None;
        }
        s.frames.leased_mask |= 1u8 << slot;
        s.frames.slot_synced_gen[slot] = frame.seq;
        s.frames.slot_dims[slot] = (frame.w, frame.h);
        let (shift_rect, shift_dy) = match frame.scroll_shift {
            Some(sh) if is_incremental && sh.dy != 0 => (
                (sh.rect.x, sh.rect.y, sh.rect.width, sh.rect.height),
                sh.dy,
            ),
            _ => ((0, 0, 0, 0), 0),
        };
        Some(ShmFrameRef {
            shm_id: s.frames.shm_id,
            slot: slot as u8,
            w: frame.w,
            h: frame.h,
            seq: frame.seq,
            base_seq: if is_incremental { frame.base_seq } else { 0 },
            partial_only: is_incremental,
            shift_rect,
            shift_dy,
            video_shift_y: frame.video_shift_y,
            dirty_spans: if is_incremental {
                frame.dirty_spans.clone()
            } else {
                vec![(0, frame.h)]
            },
            dirty_y0: if is_incremental { frame.dirty_y0 } else { 0 },
            dirty_y1: if is_incremental { frame.dirty_y1 } else { frame.h },
        })
    }

    /// Writes NV12 video planes into a free Video SHM slot.
    /// Returns `(Some(ShmVideoRef), 0)` on zero-copy SHM write, `(None, needed_bytes)`
    /// if the broker needs to allocate/grow Video SHM, or `(None, 0)` if backpressured.
    fn write_video(&self, y_plane: &[u8], uv_plane: &[u8]) -> (Option<ShmVideoRef>, u32) {
        match self.write_video_timeout(y_plane, uv_plane, Duration::from_millis(4)) {
            VideoWrite::Shared(slot) => (Some(slot), 0),
            VideoWrite::Inline(needed) => (None, needed),
            VideoWrite::Busy | VideoWrite::Unavailable => (None, 0),
        }
    }

    fn write_video_timeout(
        &self,
        y_plane: &[u8],
        uv_plane: &[u8],
        wait_timeout: Duration,
    ) -> VideoWrite {
        let Some(uv_off) = align_up(y_plane.len(), 64) else {
            return VideoWrite::Unavailable;
        };
        let Some(needed) = uv_off.checked_add(uv_plane.len()) else {
            return VideoWrite::Unavailable;
        };
        if needed == 0 || needed > 48 * 1024 * 1024 {
            return VideoWrite::Unavailable;
        }
        // Frame and video rings share the condition variable. A BGRA release
        // must not turn into a spurious NV12 drop.
        let (mut s, _) = self.wake.wait_timeout_while(lock(&self.state), wait_timeout, |s| {
            !s.closed && s.videos.fits(needed) && s.videos.free_slot(needed).is_none()
        }).unwrap_or_else(|e| e.into_inner());
        if s.closed {
            return VideoWrite::Unavailable;
        }
        if !s.videos.fits(needed) {
            return VideoWrite::Inline(needed as u32);
        }
        let Some(slot) = s.videos.free_slot(needed) else {
            return VideoWrite::Busy;
        };
        let Some(region) = s.videos.region.as_mut() else {
            return VideoWrite::Inline(needed as u32);
        };
        let Some((y_len, uv_offset, uv_len)) = region.write_nv12(slot, y_plane, uv_plane) else {
            return VideoWrite::Unavailable;
        };
        s.videos.leased_mask |= 1u8 << slot;
        VideoWrite::Shared(ShmVideoRef {
            shm_id: s.videos.shm_id,
            slot: slot as u8,
            y_len: y_len as u32,
            uv_offset: uv_offset as u32,
            uv_len: uv_len as u32,
        })
    }
}

#[derive(Default)]
struct DirectVideoTarget {
    active: bool,
    player_id: u64,
    version: u64,
    dst_rect: Rect,
    clip_rect: Rect,
    last_sent_serial: u64,
    sending: u64,
    pending: Option<ferrum_platform::Nv12Frame>,
    closed: bool,
}

enum Delivery {
    Sent,
    Retry,
    Discard,
}

impl DirectVideoTarget {
    fn latest(&self) -> u64 {
        self.last_sent_serial.max(self.sending).max(self.pending.as_ref().map_or(0, |p| p.serial))
    }

    fn enqueue(&mut self, frame: &ferrum_platform::Nv12Frame) -> bool {
        if self.closed || self.player_id == 0 || self.player_id != frame.serial >> 40
            || self.latest() >= frame.serial
        {
            return false;
        }
        self.pending = Some(frame.clone());
        self.active
    }

    fn take(&mut self) -> Option<ferrum_platform::Nv12Frame> {
        if !self.active || self.closed {
            return None;
        }
        let next = self.pending.take()?;
        self.sending = next.serial;
        Some(next)
    }

    fn complete(&mut self, frame: ferrum_platform::Nv12Frame, result: Delivery) {
        if self.sending != frame.serial {
            return;
        }
        self.sending = 0;
        match result {
            Delivery::Sent => self.last_sent_serial = self.last_sent_serial.max(frame.serial),
            // Retry the final picture after a full ring even when playback
            // has paused. A fresher picture always supersedes a waiting one.
            Delivery::Retry if self.pending.is_none() => self.pending = Some(frame),
            _ => {}
        }
    }
}

/// Thread-safe decoupled NV12 video pump invoked straight from `ferrum-media`'s
/// video decode thread, bypassing the JS/layout/paint main thread completely
/// while a single `<video>` element is promoted to a GPU overlay hole.
///
/// Strict lock discipline: `target`, `shm`, and `link.writer` are NEVER nested.
/// A monotonic `epoch` atomic guarantees no direct `VIDEO_FRAME` for an old
/// geometry can ever be written after `paint()` pauses and emits `UPDATE`.
struct DirectVideoPump {
    epoch: AtomicU64,
    target: Mutex<DirectVideoTarget>,
    ready: Condvar,
    started: std::sync::OnceLock<bool>,
    pipe: Arc<Pipe>,
    link: Arc<Link>,
    shm: Arc<ShmPools>,
}

impl DirectVideoPump {
    fn new(pipe: Arc<Pipe>, link: Arc<Link>, shm: Arc<ShmPools>) -> Arc<Self> {
        Arc::new(Self {
            epoch: AtomicU64::new(1),
            target: Mutex::default(),
            ready: Condvar::new(),
            started: std::sync::OnceLock::new(),
            pipe,
            link,
            shm,
        })
    }

    /// Pauses direct pumping (called before scroll/resize/nav or before sending
    /// `UPDATE` with a new UI frame/overlay rect).
    fn pause(&self) {
        let mut t = lock(&self.target);
        t.active = false;
        t.sending = 0;
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// Fully clears the target (called on navigation, version advance, or exit).
    fn deactivate(&self) {
        let mut t = lock(&self.target);
        t.active = false;
        t.player_id = 0;
        t.last_sent_serial = 0;
        t.sending = 0;
        t.pending = None;
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }

    fn shutdown(&self) {
        let mut t = lock(&self.target);
        t.active = false;
        t.closed = true;
        t.pending = None;
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.ready.notify_one();
    }

    /// Activates direct pumping for the promoted `<video>` right AFTER `UPDATE`
    /// has committed the matching UI hole and overlay rects to the broker.
    fn activate(
        self: &Arc<Self>,
        version: u64,
        player_id: u64,
        dst_rect: Rect,
        clip_rect: Rect,
        sent_serial: Option<u64>,
    ) {
        if player_id == 0 || version != self.pipe.interrupt.version() {
            self.deactivate();
            return;
        }
        // No extra thread on pages that never promote a video. Failure to
        // create it leaves the ordinary page-update delivery path enabled.
        if !*self.started.get_or_init(|| {
            let pump = Arc::clone(self);
            thread::Builder::new().name("Ferrum video IPC".into()).spawn(move || {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pump.send_loop()));
                pump.shutdown();
            }).is_ok()
        }) {
            return;
        }
        let mut t = lock(&self.target);
        if t.closed {
            return;
        }
        if t.player_id != player_id || t.version != version {
            t.pending = None;
        }
        let changed = t.player_id != player_id
            || t.version != version
            || t.dst_rect != dst_rect
            || t.clip_rect != clip_rect;
        if changed {
            t.last_sent_serial = 0;
            t.sending = 0;
        }
        if let Some(serial) = sent_serial {
            t.last_sent_serial = t.last_sent_serial.max(serial);
            if t.pending.as_ref().is_some_and(|p| p.serial <= serial) {
                t.pending = None;
            }
        }
        // A timer/JS tick without any geometry change must not invalidate
        // a simultaneous direct upload partway through the shared-memory copy.
        if t.active && !changed {
            return;
        }
        t.active = true;
        t.player_id = player_id;
        t.version = version;
        t.dst_rect = dst_rect;
        t.clip_rect = clip_rect;
        self.epoch.fetch_add(1, Ordering::AcqRel);
        if t.pending.is_some() {
            self.ready.notify_one();
        }
    }

    /// Do not race the direct sender by republishing its queued pictures in
    /// an UPDATE carrying exactly the same geometry.
    fn handles(&self, serial: u64, dst_rect: Rect, clip_rect: Rect) -> bool {
        let t = lock(&self.target);
        t.active
            && t.version == self.pipe.interrupt.version()
            && t.player_id == serial >> 40
            && t.latest() >= serial
            && t.dst_rect == dst_rect
            && t.clip_rect == clip_rect
    }

    /// Called by the media clock. Never wait on a shared-memory lease, the
    /// stdout writer or a broker response here. Keep one latest picture.
    fn push_frame(&self, nv12: &ferrum_platform::Nv12Frame) {
        if !nv12.is_valid() {
            return;
        }
        let mut t = lock(&self.target);
        if t.version == self.pipe.interrupt.version() && t.enqueue(nv12) {
            self.ready.notify_one();
        }
    }

    fn send_loop(&self) {
        loop {
            let (frame, epoch, version, dst, clip) = {
                let mut t = lock(&self.target);
                while !t.closed && (!t.active || t.pending.is_none()) {
                    t = self.ready.wait(t).unwrap_or_else(|e| e.into_inner());
                }
                let Some(frame) = t.take() else { return };
                (frame, self.epoch.load(Ordering::Acquire), t.version, t.dst_rect, t.clip_rect)
            };
            let result = self.transmit(&frame, epoch, version, dst, clip);
            let mut t = lock(&self.target);
            if self.epoch.load(Ordering::Acquire) == epoch && t.player_id == frame.serial >> 40 {
                t.complete(frame, result);
            }
        }
    }

    fn transmit(
        &self, nv12: &ferrum_platform::Nv12Frame, epoch: u64, version: u64,
        dst_rect: Rect, clip_rect: Rect,
    ) -> Delivery {
        let (Some(y_plane), Some(uv_plane)) = (nv12.y_plane(), nv12.uv_plane()) else {
            return Delivery::Discard;
        };
        let (shm_ref, req_bytes) = match self.shm
            .write_video_timeout(y_plane, uv_plane, Duration::from_millis(8)) {
            VideoWrite::Shared(slot) => (Some(slot), 0),
            VideoWrite::Inline(needed) => (None, needed),
            VideoWrite::Busy => return Delivery::Retry,
            VideoWrite::Unavailable => return Delivery::Discard,
        };
        let leased_slot = shm_ref.as_ref().map(|r| (r.shm_id, r.slot));
        let (wire_video, request_video_shm_bytes) = if let Some(vref) = shm_ref {
            (
                VideoOverlayWire {
                    dst_rect,
                    clip_rect,
                    width: nv12.width,
                    height: nv12.height,
                    stride_y: nv12.stride_y,
                    stride_uv: nv12.stride_uv,
                    bt709: nv12.bt709,
                    full_range: nv12.full_range,
                    serial: nv12.serial,
                    shm: Some(vref),
                    inline_uv_offset: 0,
                    inline_data: Vec::new(),
                },
                0u32,
            )
        } else if req_bytes > 0 && (req_bytes as usize) <= 32 * 1024 * 1024 {
            let uv_off = align_up(y_plane.len(), 64).unwrap_or(y_plane.len());
            let mut inline = Vec::with_capacity(uv_off + uv_plane.len());
            inline.extend_from_slice(y_plane);
            inline.resize(uv_off, 0);
            inline.extend_from_slice(uv_plane);
            (
                VideoOverlayWire {
                    dst_rect,
                    clip_rect,
                    width: nv12.width,
                    height: nv12.height,
                    stride_y: nv12.stride_y,
                    stride_uv: nv12.stride_uv,
                    bt709: nv12.bt709,
                    full_range: nv12.full_range,
                    serial: nv12.serial,
                    shm: None,
                    inline_uv_offset: uv_off as u32,
                    inline_data: inline,
                },
                req_bytes,
            )
        } else {
            return Delivery::Discard;
        };

        let packet = Packet::new(
            VIDEO_FRAME,
            version,
            &DirectVideoPacket {
                video: wire_video,
                request_video_shm_bytes,
            },
        );
        let sent = packet.is_ok_and(|packet| {
            let out = lock(&self.link.writer);
            // Re-verify epoch while holding `link.writer` so a paused/stale frame
            // can never overtake `UPDATE` on the stdout pipe.
            if self.epoch.load(Ordering::Acquire) != epoch
                || version != self.pipe.interrupt.version()
            {
                false
            } else {
                let mut stream = out.lock();
                packet.send(&mut stream).is_ok()
            }
        });

        if sent {
            return Delivery::Sent;
        }
        if let Some((shm_id, slot)) = leased_slot {
            // Packet creation and delivery may both fail. Release outside the
            // writer lock, or a cancelled upload can exhaust the video ring.
            self.shm.release(ShmRelease { kind: SHM_KIND_VIDEO, shm_id, slot });
        }
        Delivery::Discard
    }
}

struct Call {
    sender: SyncSender<Option<Vec<u8>>>,
    progress: Option<ipc::Progress>,
}

/// One reader demultiplexes broker responses, ticks and real user input.
/// A connection can never tell the browser to open a local pipe by name.
struct Link {
    writer: Mutex<Stdout>,
    next: AtomicU64,
    pending: Mutex<HashMap<u64, Call>>,
}
impl Link {
    fn rpc(
        &self,
        kind: Service,
        mut data: Vec<u8>,
        options: ipc::RequestOptions,
    ) -> io::Result<Vec<u8>> {
        let ipc::RequestOptions { progress, lifetime } = options;
        let cancelled = || lifetime.as_ref().is_some_and(|token| token.strong_count() == 0);
        if cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::sync_channel(1);
        {
            let mut table = lock(&self.pending);
            if table.len() >= 128 {
                return Err(ipc::invalid());
            }
            table.insert(
                id,
                Call {
                    sender: tx,
                    progress,
                },
            );
        }
        let result = (|| {
            // Keep the potentially large binary body contiguous. The last
            // byte identifies the service; only the fixed call tag takes it.
            data.extend(kind.encode()?);
            write_packet(
                &self.writer,
                Packet {
                    tag: CALL,
                    id,
                    bytes: data,
                },
            )?;
            // Progress packets normally wake the worker on cancellation.
            // Also handle a stalled peer that never sends another byte.
            let deadline = std::time::Instant::now() + Duration::from_secs(180);
            let reply = loop {
                if cancelled() {
                    break Ok(None);
                }
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                let wait = if lifetime.is_some() {
                    remaining.min(Duration::from_millis(100))
                } else {
                    remaining
                };
                match rx.recv_timeout(wait) {
                    Err(mpsc::RecvTimeoutError::Timeout) if wait < remaining => continue,
                    result => break result,
                }
            };
            match reply {
                Ok(Some(result)) => Ok(result),
                Ok(None) => {
                    // The pipe reader must remain free to drain other RPCs.
                    // Send the cancellation from the original requesting thread.
                    write_packet(
                        &self.writer,
                        Packet {
                            tag: ABANDON,
                            id,
                            bytes: Vec::new(),
                        },
                    )?;
                    Err(io::ErrorKind::Interrupted.into())
                }
                Err(_) => Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "browser request timed out",
                )),
            }
        })();
        lock(&self.pending).remove(&id);
        result
    }
    fn response(&self, msg: Packet) {
        if let Some(call) = lock(&self.pending).remove(&msg.id) {
            let _ = call.sender.try_send(Some(msg.bytes));
        }
    }
    fn progress(&self, msg: Packet) {
        let hook = lock(&self.pending)
            .get(&msg.id)
            .and_then(|call| call.progress.clone());
        if let Some(hook) = hook
            && !hook(&msg.bytes)
            && let Some(call) = lock(&self.pending).remove(&msg.id)
        {
            let _ = call.sender.try_send(None);
        }
    }
    fn peer(self: &Arc<Self>) -> Peer {
        let link: Weak<Link> = Arc::downgrade(self);
        Peer::with_options(move |kind, bytes, options| {
            link.upgrade()
                .ok_or_else(ipc::invalid)?
                .rpc(kind, bytes, options)
        })
    }
}

fn incoming(
    input: &mut StdinLock<'_>,
    pipe: &Pipe,
    link: &Link,
    shm: &ShmPools,
    direct_video: &DirectVideoPump,
) -> io::Result<()> {
    loop {
        let packet = Packet::receive(input)?;
        match packet.tag {
            WORK => {
                let work = Work::decode(&packet.bytes)?;
                let mut state = pipe.lock();
                if work.version < pipe.interrupt.version() || work.serial < state.serial {
                    return Err(ipc::invalid());
                }
                if work.version != pipe.interrupt.version() {
                    direct_video.deactivate();
                    pipe.interrupt.advance_to(work.version);
                    state.input.clear();
                    state.video_gaps.clear();
                    state.output = Output::default();
                }
                let resized = (state.view.w, state.view.h) != (work.view.w, work.view.h);
                state.view = work.view;
                state.serial = work.serial;
                state.force_full_paint |= work.force_full_paint;
                state.tick = true;
                let room = MAX_INPUT.saturating_sub(state.video_gaps.len());
                state.video_gaps.extend(work.video_gaps.into_iter().take(room));
                let mut urgent_input = false;
                for event in work.input {
                    urgent_input |= event.requests_yield();
                    state.enqueue(event);
                }
                if urgent_input || resized {
                    pipe.interrupt.request_yield();
                }
                pipe.wake.notify_one();
            }
            SHM_ATTACH => {
                let attach = ShmAttach::decode(&packet.bytes)?;
                shm.attach(attach);
            }
            SHM_RELEASE => {
                let rel = ShmRelease::decode(&packet.bytes)?;
                shm.release(rel);
            }
            PROGRESS => link.progress(packet),
            REPLY => link.response(packet),
            CLOSE => return Ok(()),
            _ => return Err(ipc::invalid()),
        }
    }
}
fn paint(
    init: Init,
    pipe: Arc<Pipe>,
    link: Arc<Link>,
    shm: Arc<ShmPools>,
    direct_video: Arc<DirectVideoPump>,
) -> io::Result<()> {
    let http = HttpClient::for_renderer(link.peer());
    let mut store = BrowserStorage::in_memory();
    store.resource_cache_scope = init.resource_cache_scope;
    // Host-issued ephemeral base for this document process: scopes of opaque
    // sandboxed frames derive from it as `base | offset`, so renderers never
    // collide and never share artifacts. The base travels with the tab so
    // every opaque frame of this document draws offsets from the same range.
    if !crate::resource_cache::set_ephemeral_scope_base(init.ephemeral_scope_base) {
        return Err(ipc::invalid());
    }
    store.ephemeral_scope_base = init.ephemeral_scope_base;
    store.settings.js_enabled = init.js;
    store.settings.search_template = init.search_template;
    store.settings.default_zoom = init.zoom;
    store.settings.dark_mode = init.view.dark;
    store.settings.reduced_motion = if init.view.reduced_motion {
        crate::storage::ReducedMotionPreference::Reduce
    } else {
        crate::storage::ReducedMotionPreference::Off
    };
    store.settings.language = init.view.lang;
    let mut last_view = init.view;
    let mut renderer = Renderer::new(
        pipe.clone(),
        init.tab,
        init.url,
        http,
        store,
        init.view,
        init.user_activated,
        init.popup,
        None,
    );
    let seed = init.seed;
    if seed.generation == 0
        || seed.cursor >= seed.count
        || seed.count > ferrum_js::history::MAX_ENTRIES
    {
        return Err(ipc::invalid());
    }
    renderer
        .tab
        .seed_document(seed.generation, seed.group, seed.count, seed.cursor);
    let mut previous = None;
    let mut scratch = Vec::new();
    let mut last_ack = None;
    let mut reported = (0, 0);
    let mut last_cache_scopes = renderer.tab.ephemeral_cache_scopes();
    let mut motion = motion::MotionPump::default();
    let mut held_for_input = false;
    while let Some(work) = pipe.work() {
        let version = work.version;
        let may_move_video = work.view.w != last_view.w
            || work.view.h != last_view.h
            || work.view.visible != last_view.visible
            || work.view.gpu_video != last_view.gpu_video
            || work.input.iter().any(|ev| {
                matches!(
                    ev,
                    Input::Scroll(..)
                        | Input::Leave
                        | Input::Task(
                            Command::Navigate(..)
                                | Command::Back
                                | Command::Forward
                                | Command::Zoom(..)
                                | Command::ScrollBy(..)
                                | Command::Reflow(..)
                        )
                )
            });
        last_view = work.view;
        if may_move_video {
            direct_video.pause();
        }
        // Commit the last presented scroll offset before hit testing another
        // input. During a timer/network turn let the compositor keep moving
        // until the JS callback returns and we can paint the next frame.
        let previewed = (!work.input.is_empty() || may_move_video || work.view.reduced_motion)
            && motion.take_preview(&link);
        if !work.input.is_empty() || may_move_video || work.view.reduced_motion {
            motion.finish_scroll(&mut renderer.tab, &link, version);
        }
        pipe.interrupt.run(version, || {
            renderer.render_with_scroll(work, previewed, |tab| {
                if motion.needs_handoff(tab) {
                    motion.finish_scroll(tab, &link, version);
                }
            })
        });
        if !last_view.visible || !last_view.gpu_video {
            // Hidden tabs skip page paint. Do not reactivate a retained target
            // and continue uploading every frame to an invisible viewport.
            renderer.video_target = None;
        }
        let mut out = {
            let mut state = pipe.lock();
            if state.closed || version != pipe.interrupt.version() {
                direct_video.deactivate();
                continue;
            }
            // A busy callback may return a status with the old scroll offset
            // while the wheel already shown by the compositor is queued.
            // Merge this output into the next turn, which applies the live
            // input, rather than sending a one-frame rewind. Hold at most once.
            if !held_for_input && motion.has_preview()
                && state.input.iter().any(|ev| matches!(ev, Input::Wheel(..)))
            {
                state.force_full_paint = true;
                held_for_input = true;
                continue;
            }
            held_for_input = false;
            let mut out = std::mem::take(&mut state.output);
            // A sandboxed iframe can appear or disappear without a paint or
            // loading change; publish its ephemeral cache scopes so the UI
            // shell can release them when the tab closes.
            let cache_scopes = renderer.tab.ephemeral_cache_scopes();
            if cache_scopes != last_cache_scopes
                || out.status.as_ref().is_some_and(|s| s.cache_scopes != cache_scopes)
            {
                last_cache_scopes = cache_scopes;
                let status = out.status.get_or_insert_with(|| Status::new(&renderer.tab));
                status.cache_scopes = last_cache_scopes.clone();
            }
            out
        };
        // A page repaint needs UI pixels, but not another copy of the NV12
        // planes if the direct pump already filled the same hole.
        if let Some(Some(layer)) = out.video.as_ref()
            && let VideoPlanes::Owned(nv12) = &layer.planes
            && direct_video.handles(nv12.serial, layer.dst_rect, layer.clip_rect)
        {
            out.video = None;
        }
        let stats = renderer.tab.http.cache.stats();
        let segments = (stats.mse_retained, stats.mse_appended);
        if last_ack == Some(out.ack)
            && segments == reported
            && out.status.is_none()
            && out.frame.is_none()
            && out.video.is_none()
            && out.inspector.is_none()
            && out.opened.is_empty()
            && out.popup_ops.is_empty()
            && out.icon.is_none()
            && out.pointer.is_none()
            && out.context.is_none()
        {
            if let Some((pid, dst, clip)) = renderer.video_target
                && version == pipe.interrupt.version()
            {
                direct_video.activate(version, pid, dst, clip, None);
            } else {
                direct_video.deactivate();
            }
            continue;
        }
        last_ack = Some(out.ack);
        reported = segments;

        if out.video.is_some() || renderer.video_target.is_none() {
            direct_video.pause();
        }
        // The compositor may keep presenting the last committed scene during
        // JS. Stop it before sending a new surface so no older sample can win.
        if out.frame.is_some() || may_move_video || !last_view.visible || last_view.reduced_motion {
            motion.pause(&link, out.frame.as_mut());
        }

        let mut frame_shm = None;
        if let Some(frame) = out.frame.as_ref() {
            frame_shm = shm.write_frame(frame);
        }

        let mut request_video_shm_bytes = 0u32;
        let video_wire: Option<Option<VideoOverlayWire>> = match out.video.take() {
            None => None,
            Some(None) => Some(None),
            Some(Some(layer)) => {
                if let VideoPlanes::Owned(nv12) = layer.planes
                    && let (Some(y_plane), Some(uv_plane)) = (nv12.y_plane(), nv12.uv_plane())
                {
                    let (shm_ref, req_bytes) = shm.write_video(y_plane, uv_plane);
                    if req_bytes > 0 {
                        request_video_shm_bytes = req_bytes;
                    }
                    if let Some(vref) = shm_ref {
                        Some(Some(VideoOverlayWire {
                            dst_rect: layer.dst_rect,
                            clip_rect: layer.clip_rect,
                            width: nv12.width,
                            height: nv12.height,
                            stride_y: nv12.stride_y,
                            stride_uv: nv12.stride_uv,
                            bt709: nv12.bt709,
                            full_range: nv12.full_range,
                            serial: nv12.serial,
                            shm: Some(vref),
                            inline_uv_offset: 0,
                            inline_data: Vec::new(),
                        }))
                    } else if req_bytes > 0 && (req_bytes as usize) <= 32 * 1024 * 1024 {
                        // First frame before lazy Video SHM attaches: carry inline so
                        // playback starts immediately without waiting a round-trip.
                        let uv_off = align_up(y_plane.len(), 64).unwrap_or(y_plane.len());
                        let mut inline = Vec::with_capacity(uv_off + uv_plane.len());
                        inline.extend_from_slice(y_plane);
                        inline.resize(uv_off, 0);
                        inline.extend_from_slice(uv_plane);
                        Some(Some(VideoOverlayWire {
                            dst_rect: layer.dst_rect,
                            clip_rect: layer.clip_rect,
                            width: nv12.width,
                            height: nv12.height,
                            stride_y: nv12.stride_y,
                            stride_uv: nv12.stride_uv,
                            bt709: nv12.bt709,
                            full_range: nv12.full_range,
                            serial: nv12.serial,
                            shm: None,
                            inline_uv_offset: uv_off as u32,
                            inline_data: inline,
                        }))
                    } else {
                        // All 3 Video SHM slots are already queued in-flight; drop redundant frame.
                        None
                    }
                } else {
                    None
                }
            }
        };

        let sent_serial = video_wire.as_ref().and_then(Option::as_ref).map(|v| v.serial);
        let used_frame_shm = frame_shm.is_some();
        let (update, frame) = Update::from_output(
            out,
            previous.as_ref(),
            segments,
            frame_shm,
            video_wire,
            request_video_shm_bytes,
        );
        let packet = Packet::new(UPDATE, version, &update)?;
        {
            let out = lock(&link.writer);
            if frame.is_none() {
                motion.refresh(&update);
            }
            let mut stream = out.lock();
            packet.send(&mut stream)?;
            if let (Some(delta), Some(frame)) = (&update.delta, &frame) {
                delta.send(frame, &mut stream, &mut scratch)?;
            }
        }
        if let Some((pid, dst, clip)) = renderer.video_target
            && version == pipe.interrupt.version()
        {
            direct_video.activate(version, pid, dst, clip, sent_serial);
        } else {
            direct_video.deactivate();
        }
        if let Some(frame) = frame {
            if used_frame_shm {
                if let Some(status) = &update.status {
                    motion.arm(&mut renderer, &frame, &link, &shm, version, &update, status);
                }
                // Immediately recycle the single retained buffer back to `Renderer`
                // so scroll-blit and partial repaints always hit the clean retained buffer!
                previous = None;
                if let Some(pixels) = frame.into_owned_pixels() {
                    pipe.lock().spare = pixels;
                }
            } else if let Some(old) = previous.replace(frame)
                && let Some(pixels) = old.into_owned_pixels()
            {
                pipe.lock().spare = pixels;
            }
        }
    }
    Ok(())
}
pub(super) fn serve() -> io::Result<()> {
    let mut input = io::stdin().lock();
    let link = Arc::new(Link {
        writer: Mutex::new(io::stdout()),
        next: AtomicU64::new(1),
        pending: Mutex::default(),
    });
    let shm = ShmPools::new();
    write_packet(&link.writer, Packet::new(HELLO, 0, &std::process::id())?)?;
    let start = Packet::receive(&mut input)?;
    if start.tag != INIT {
        return Err(ipc::invalid());
    }
    let init = Init::decode(&start.bytes)?;
    ferrum_js::seed_net_request_namespace(init.net_epoch_id);
    crate::tab::seed_net_clock_base_ms(init.net_clock_base_ms);
    let pipe = Pipe::new(init.view);
    let direct_video = DirectVideoPump::new(pipe.clone(), link.clone(), shm.clone());
    let sink_pump = Arc::clone(&direct_video);
    ferrum_platform::d3d11::set_direct_nv12_sink(Some(Arc::new(move |frame| {
        sink_pump.push_frame(frame);
    })));
    let page = pipe.clone();
    let port = link.clone();
    let page_shm = shm.clone();
    let page_direct = direct_video.clone();
    let _thread = thread::Builder::new()
        .name("Ferrum document".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                paint(init, page, port, page_shm, page_direct)
            }));
            if !matches!(result, Ok(Ok(()))) {
                std::process::exit(72);
            }
        })?;
    let result = incoming(&mut input, &pipe, &link, &shm, &direct_video);
    direct_video.shutdown();
    ferrum_platform::d3d11::set_direct_nv12_sink(None);
    shm.close();
    pipe.stop();
    lock(&link.pending).clear();
    result
}

#[cfg(test)]
mod video_pump_tests {
    use super::*;

    fn picture(number: u64) -> ferrum_platform::Nv12Frame {
        ferrum_platform::Nv12Frame {
            width: 8,
            height: 4,
            stride_y: 8,
            stride_uv: 8,
            uv_offset: 32,
            bt709: true,
            full_range: false,
            serial: (1 << 40) | number,
            data: Arc::from(vec![128; 48]),
        }
    }

    #[test]
    fn newest_video_supersedes_queued_and_busy_frames_but_retries_the_last_picture() {
        let mut target = DirectVideoTarget {
            active: true,
            player_id: 1,
            ..Default::default()
        };
        let mut other = picture(1);
        other.serial = (2 << 40) | 1;
        assert!(!target.enqueue(&other));
        assert!(target.enqueue(&picture(1)));
        assert!(target.enqueue(&picture(2)));
        let second = target.take().unwrap();
        assert_eq!(second.serial, picture(2).serial);
        assert!(!target.enqueue(&picture(1)));
        assert!(target.enqueue(&picture(3)));
        target.complete(second, Delivery::Retry);
        let third = target.take().unwrap();
        assert_eq!(third.serial, picture(3).serial);
        target.complete(third, Delivery::Retry);
        let retried = target.take().unwrap();
        assert_eq!(retried.serial, picture(3).serial);
        target.complete(retried, Delivery::Sent);
        assert!(!target.enqueue(&picture(3)));
        assert!(target.take().is_none());
    }

    #[test]
    fn video_callback_returns_while_the_shared_stdout_writer_is_blocked() {
        let pipe = Pipe::new(View {
            w: 320, h: 200, visible: true, focused: true,
            dark: false, reduced_motion: false, preserve_net_log: false, lang: crate::i18n::Language::En, caret: false, panel: None, gpu_video: true,
        });
        let version = pipe.interrupt.version();
        let link = Arc::new(Link {
            writer: Mutex::new(io::stdout()),
            next: AtomicU64::new(1),
            pending: Mutex::default(),
        });
        let pump = DirectVideoPump::new(pipe, Arc::clone(&link), ShmPools::new());
        let rect = Rect { x: 0., y: 0., width: 320., height: 200. };
        let held = lock(&link.writer);
        pump.activate(version, 1, rect, rect, None);
        let epoch = pump.epoch.load(Ordering::Acquire);
        pump.activate(version, 1, rect, rect, None);
        assert_eq!(pump.epoch.load(Ordering::Acquire), epoch);
        let producer = Arc::clone(&pump);
        let (done, received) = mpsc::channel();
        let sender = thread::spawn(move || {
            for i in 1..=120 {
                producer.push_frame(&picture(i));
            }
            let _ = done.send(());
        });
        let fast = received.recv_timeout(Duration::from_secs(2)).is_ok();
        let queued = pump.handles(picture(120).serial, rect, rect);
        // Invalidate the pending packet before releasing the test writer.
        pump.shutdown();
        drop(held);
        sender.join().unwrap();
        assert!(fast, "the video clock waited on the IPC writer");
        assert!(queued);
        assert!(!pump.handles(picture(120).serial, rect, rect));
    }
}
