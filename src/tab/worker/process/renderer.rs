use super::*;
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
    fn write_frame(&self, frame: &Frame, frame_gen: u64) -> Option<ShmFrameRef> {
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

        let synced = s.frames.slot_synced_gen[slot] == frame_gen.saturating_sub(1)
            && s.frames.slot_dims[slot] == (frame.w, frame.h)
            && frame_gen > 1
            && frame.dirty_y1 > frame.dirty_y0
            && (frame.dirty_y0 != 0 || frame.dirty_y1 != frame.h);
        let (copy_y0, copy_y1) = if synced {
            (frame.dirty_y0, frame.dirty_y1)
        } else {
            (0, frame.h)
        };

        let region = s.frames.region.as_mut()?;
        if !region.write_bgra_rows(
            slot,
            frame.pixels_slice(),
            frame.w,
            frame.h,
            copy_y0,
            copy_y1,
        ) {
            return None;
        }
        s.frames.leased_mask |= 1u8 << slot;
        s.frames.slot_synced_gen[slot] = frame_gen;
        s.frames.slot_dims[slot] = (frame.w, frame.h);
        Some(ShmFrameRef {
            shm_id: s.frames.shm_id,
            slot: slot as u8,
            w: frame.w,
            h: frame.h,
            dirty_y0: frame.dirty_y0,
            dirty_y1: frame.dirty_y1,
        })
    }

    /// Writes NV12 video planes into a free Video SHM slot.
    /// Returns `(Some(ShmVideoRef), 0)` on zero-copy SHM write, `(None, needed_bytes)`
    /// if the broker needs to allocate/grow Video SHM, or `(None, 0)` if backpressured.
    fn write_video(&self, y_plane: &[u8], uv_plane: &[u8]) -> (Option<ShmVideoRef>, u32) {
        self.write_video_timeout(y_plane, uv_plane, Duration::from_millis(4))
    }

    fn write_video_timeout(
        &self,
        y_plane: &[u8],
        uv_plane: &[u8],
        wait_timeout: Duration,
    ) -> (Option<ShmVideoRef>, u32) {
        let Some(uv_off) = align_up(y_plane.len(), 64) else {
            return (None, 0);
        };
        let Some(needed) = uv_off.checked_add(uv_plane.len()) else {
            return (None, 0);
        };
        if needed == 0 || needed > 48 * 1024 * 1024 {
            return (None, 0);
        }
        let mut s = lock(&self.state);
        if !s.videos.fits(needed) {
            return (None, needed as u32);
        }
        let slot = match s.videos.free_slot(needed) {
            Some(i) => i,
            None => {
                if wait_timeout.is_zero() {
                    return (None, 0);
                }
                let (guard, _) = self
                    .wake
                    .wait_timeout(s, wait_timeout)
                    .unwrap_or_else(|e| e.into_inner());
                s = guard;
                if s.closed {
                    return (None, 0);
                }
                match s.videos.free_slot(needed) {
                    Some(i) => i,
                    None => return (None, 0),
                }
            }
        };
        let Some(region) = s.videos.region.as_mut() else {
            return (None, needed as u32);
        };
        let Some((y_len, uv_offset, uv_len)) = region.write_nv12(slot, y_plane, uv_plane) else {
            return (None, needed as u32);
        };
        s.videos.leased_mask |= 1u8 << slot;
        (
            Some(ShmVideoRef {
                shm_id: s.videos.shm_id,
                slot: slot as u8,
                y_len: y_len as u32,
                uv_offset: uv_offset as u32,
                uv_len: uv_len as u32,
            }),
            0,
        )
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
    pipe: Arc<Pipe>,
    link: Arc<Link>,
    shm: Arc<ShmPools>,
}

impl DirectVideoPump {
    fn new(pipe: Arc<Pipe>, link: Arc<Link>, shm: Arc<ShmPools>) -> Arc<Self> {
        Arc::new(Self {
            epoch: AtomicU64::new(1),
            target: Mutex::default(),
            pipe,
            link,
            shm,
        })
    }

    /// Pauses direct pumping (called before scroll/resize/nav or before sending
    /// `UPDATE` with a new UI frame/overlay rect).
    fn pause(&self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        lock(&self.target).active = false;
    }

    /// Fully clears the target (called on navigation, version advance, or exit).
    fn deactivate(&self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        let mut t = lock(&self.target);
        t.active = false;
        t.player_id = 0;
        t.last_sent_serial = 0;
    }

    /// Activates direct pumping for the promoted `<video>` right AFTER `UPDATE`
    /// has committed the matching UI hole and overlay rects to the broker.
    fn activate(
        &self,
        version: u64,
        player_id: u64,
        dst_rect: Rect,
        clip_rect: Rect,
        sent_serial: u64,
    ) {
        if player_id == 0 || version != self.pipe.interrupt.version() {
            self.deactivate();
            return;
        }
        let mut t = lock(&self.target);
        let switched_player = t.player_id != player_id;
        t.active = true;
        t.player_id = player_id;
        t.version = version;
        t.dst_rect = dst_rect;
        t.clip_rect = clip_rect;
        if switched_player || sent_serial > t.last_sent_serial {
            t.last_sent_serial = sent_serial;
        }
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// True if the direct pump already transmitted `serial` at the exact same geometry.
    fn already_sent(&self, serial: u64, dst_rect: Rect, clip_rect: Rect) -> bool {
        let t = lock(&self.target);
        t.active
            && t.last_sent_serial == serial
            && t.dst_rect == dst_rect
            && t.clip_rect == clip_rect
    }

    /// Called on the `ferrum-media` decode thread as soon as a new `Nv12Frame` is ready.
    fn push_frame(&self, nv12: &ferrum_platform::Nv12Frame) {
        let player_id = nv12.serial >> 40;
        if player_id == 0 || !nv12.is_valid() {
            return;
        }
        let (epoch, version, dst_rect, clip_rect) = {
            let mut t = lock(&self.target);
            if !t.active || t.player_id != player_id || t.last_sent_serial == nv12.serial {
                return;
            }
            if t.version != self.pipe.interrupt.version() {
                t.active = false;
                return;
            }
            (
                self.epoch.load(Ordering::Acquire),
                t.version,
                t.dst_rect,
                t.clip_rect,
            )
        };

        let (Some(y_plane), Some(uv_plane)) = (nv12.y_plane(), nv12.uv_plane()) else {
            return;
        };
        let (shm_ref, req_bytes) =
            self.shm
                .write_video_timeout(y_plane, uv_plane, Duration::from_millis(2));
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
            // Video SHM ring full / broker busy; drop redundant intermediate frame without stalling decode.
            return;
        };

        let Ok(packet) = Packet::new(
            VIDEO_FRAME,
            version,
            &DirectVideoPacket {
                video: wire_video,
                request_video_shm_bytes,
            },
        ) else {
            return;
        };

        let sent = {
            let out = lock(&self.link.writer);
            // Re-verify epoch while holding `link.writer` so a paused/stale frame
            // can never overtake `UPDATE` on the stdout pipe.
            if self.epoch.load(Ordering::Acquire) != epoch
                || version != self.pipe.interrupt.version()
            {
                // Release the Video SHM slot we leased if we abort before sending!
                if let Some((shm_id, slot)) = leased_slot {
                    self.shm.release(ShmRelease {
                        kind: SHM_KIND_VIDEO,
                        shm_id,
                        slot,
                    });
                }
                false
            } else {
                let mut stream = out.lock();
                packet.send(&mut stream).is_ok()
            }
        };

        if sent {
            let mut t = lock(&self.target);
            if self.epoch.load(Ordering::Acquire) == epoch && t.player_id == player_id {
                t.last_sent_serial = nv12.serial;
            }
        }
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
        progress: Option<ipc::Progress>,
    ) -> io::Result<Vec<u8>> {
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
            match rx.recv_timeout(Duration::from_secs(180)) {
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
        Peer::with_progress(move |kind, bytes, progress| {
            link.upgrade()
                .ok_or_else(ipc::invalid)?
                .rpc(kind, bytes, progress)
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
                    state.output = Output::default();
                }
                state.view = work.view;
                state.serial = work.serial;
                state.tick = true;
                for event in work.input {
                    state.enqueue(event);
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
    store.settings.js_enabled = init.js;
    store.settings.search_template = init.search_template;
    store.settings.default_zoom = init.zoom;
    store.settings.dark_mode = init.view.dark;
    let mut last_view = init.view;
    let mut renderer = Renderer::new(
        pipe.clone(),
        init.tab,
        init.url,
        http,
        store,
        init.view,
        init.user_activated,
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
    let mut frame_gen = 0u64;
    while let Some(work) = pipe.work() {
        let version = work.version;
        let may_move_video = work.view.w != last_view.w
            || work.view.h != last_view.h
            || work.view.visible != last_view.visible
            || work.view.gpu_video != last_view.gpu_video
            || work.input.iter().any(|ev| {
                matches!(
                    ev,
                    Input::Wheel(..)
                        | Input::Scroll(..)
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
        pipe.interrupt.run(version, || renderer.render(work));
        let mut out = {
            let mut state = pipe.lock();
            if state.closed || version != pipe.interrupt.version() {
                direct_video.deactivate();
                continue;
            }
            std::mem::take(&mut state.output)
        };
        // Avoid duplicating a pure video-only frame that the direct NV12 pump
        // already sent to the broker at the exact same geometry.
        if out.frame.is_none()
            && let Some(Some(layer)) = out.video.as_ref()
            && let VideoPlanes::Owned(nv12) = &layer.planes
            && direct_video.already_sent(nv12.serial, layer.dst_rect, layer.clip_rect)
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
            && out.icon.is_none()
            && out.pointer.is_none()
        {
            if let Some((pid, dst, clip, serial)) = renderer.video_target
                && version == pipe.interrupt.version()
            {
                direct_video.activate(version, pid, dst, clip, serial);
            } else {
                direct_video.deactivate();
            }
            continue;
        }
        last_ack = Some(out.ack);
        reported = segments;

        if out.frame.is_some() || out.video.is_some() || renderer.video_target.is_none() {
            direct_video.pause();
        }

        let mut frame_shm = None;
        if let Some(frame) = out.frame.as_ref() {
            frame_gen = frame_gen.wrapping_add(1).max(1);
            frame_shm = shm.write_frame(frame, frame_gen);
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
            let mut stream = out.lock();
            packet.send(&mut stream)?;
            if let (Some(delta), Some(frame)) = (&update.delta, &frame) {
                delta.send(frame, &mut stream, &mut scratch)?;
            }
        }
        if let Some((pid, dst, clip, serial)) = renderer.video_target
            && version == pipe.interrupt.version()
        {
            direct_video.activate(version, pid, dst, clip, serial);
        } else {
            direct_video.deactivate();
        }
        if let Some(frame) = frame {
            if used_frame_shm {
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
    direct_video.deactivate();
    ferrum_platform::d3d11::set_direct_nv12_sink(None);
    shm.close();
    pipe.stop();
    lock(&link.pending).clear();
    result
}
