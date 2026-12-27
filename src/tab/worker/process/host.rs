use super::permissions::Permissions;
use super::*;
use ferrum_js::{StorageBroker, channels::ChannelBroker};
use ferrum_net::broker::{Network, Sockets};
use ferrum_platform::shm::{MAX_SHM_TOTAL_BYTES, ShmBrokerRegion, align_up};
use std::fs::File;

const SHM_SLOTS: usize = 3;
const MAX_VIDEO_SHM_SLOT: usize = 48 * 1024 * 1024;
type Writer = Arc<Mutex<File>>;
type Gate = Arc<Mutex<Permissions>>;

#[derive(Default)]
struct ShmRegistry {
    next_id: u32,
    frames: VecDeque<(u32, Arc<ShmBrokerRegion>)>,
    videos: VecDeque<(u32, Arc<ShmBrokerRegion>)>,
}

impl ShmRegistry {
    fn get_frame(&self, id: u32) -> Option<Arc<ShmBrokerRegion>> {
        self.frames
            .iter()
            .rev()
            .find(|(k, _)| *k == id)
            .map(|(_, r)| Arc::clone(r))
    }
    fn get_video(&self, id: u32) -> Option<Arc<ShmBrokerRegion>> {
        self.videos
            .iter()
            .rev()
            .find(|(k, _)| *k == id)
            .map(|(_, r)| Arc::clone(r))
    }
    fn current_frame_slot_bytes(&self) -> usize {
        self.frames.back().map_or(0, |(_, r)| r.slot_bytes())
    }
    fn current_video_slot_bytes(&self) -> usize {
        self.videos.back().map_or(0, |(_, r)| r.slot_bytes())
    }
    fn allocate(
        &mut self,
        kind: u8,
        slot_bytes: usize,
        process: &sandbox::Process,
    ) -> io::Result<ShmAttach> {
        let region = Arc::new(ShmBrokerRegion::new(slot_bytes, SHM_SLOTS)?);
        let handle = process.duplicate_shm(&region)?;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        let list = if kind == SHM_KIND_FRAME {
            &mut self.frames
        } else {
            &mut self.videos
        };
        list.push_back((id, Arc::clone(&region)));
        while list.len() > 2 {
            list.pop_front();
        }
        Ok(ShmAttach {
            kind,
            shm_id: id,
            handle,
            slot_bytes: region.slot_bytes() as u32,
            slot_count: region.slot_count() as u8,
        })
    }
}

fn ensure_frame_shm(
    reg: &Mutex<ShmRegistry>,
    process: &sandbox::Process,
    writer: &Writer,
    w: u32,
    h: u32,
) {
    let Some(needed) = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return;
    };
    if needed == 0 {
        return;
    }
    let max_slot = MAX_SHM_TOTAL_BYTES / SHM_SLOTS;
    if needed > max_slot {
        return;
    }
    let mut table = lock(reg);
    if table.current_frame_slot_bytes() >= needed {
        return;
    }
    let with_headroom = needed
        .max(2 * 1024 * 1024)
        .saturating_add(needed / 4)
        .min(max_slot);
    let Some(slot_bytes) = align_up(with_headroom, 65536).filter(|&b| b <= max_slot) else {
        return;
    };
    if let Ok(attach) = table.allocate(SHM_KIND_FRAME, slot_bytes, process) {
        drop(table);
        if let Ok(pkt) = Packet::new(SHM_ATTACH, 0, &attach) {
            let _ = write_packet(writer, pkt);
        }
    }
}

fn ensure_video_shm(
    reg: &Mutex<ShmRegistry>,
    process: &sandbox::Process,
    writer: &Writer,
    needed: usize,
) {
    if needed == 0 || needed > MAX_VIDEO_SHM_SLOT {
        return;
    }
    let mut table = lock(reg);
    if table.current_video_slot_bytes() >= needed {
        return;
    }
    let with_headroom = needed
        .max(2 * 1024 * 1024)
        .saturating_add(needed / 4)
        .min(MAX_VIDEO_SHM_SLOT);
    let Some(slot_bytes) = align_up(with_headroom, 65536).filter(|&b| b <= MAX_VIDEO_SHM_SLOT)
    else {
        return;
    };
    if let Ok(attach) = table.allocate(SHM_KIND_VIDEO, slot_bytes, process) {
        drop(table);
        if let Ok(pkt) = Packet::new(SHM_ATTACH, 0, &attach) {
            let _ = write_packet(writer, pkt);
        }
    }
}

struct Document {
    network: Network,
    requested: Url,
    internal: Option<Url>,
    alive: Arc<()>,
    visited: bool,
}
const MAX_ACTIVE_HOST_FETCHES: usize = 64;
const MAX_QUEUED_HOST_FETCHES: usize = 1024;
const MAX_HOST_FETCH_BYTES: usize = 128 * 1024 * 1024;

struct QueuedFetch {
    id: u64,
    bytes: Vec<u8>,
    network: Network,
    live: std::sync::Weak<()>,
    writer: Writer,
    token: Option<Arc<()>>,
}

#[derive(Default)]
struct Flights {
    // Cancelled jobs still consume a slot until their worker has exited.
    active: HashMap<u64, Option<Arc<()>>>,
    queued: VecDeque<QueuedFetch>,
    bytes: usize,
}

fn live_flight_count(used: &Flights) -> u16 {
    let active_live = used.active.values().filter(|t| t.is_some()).count();
    let queued_live = used
        .queued
        .iter()
        .filter(|q| q.token.is_some() && q.live.upgrade().is_some())
        .count();
    active_live
        .saturating_add(queued_live)
        .min(u16::MAX as usize) as u16
}

struct FlightGuard {
    id: u64,
    size: usize,
    permits: Arc<Mutex<Flights>>,
    inflight_count: Arc<std::sync::atomic::AtomicU16>,
    pipe: Arc<Pipe>,
}

impl Drop for FlightGuard {
    fn drop(&mut self) {
        let mut to_launch = Vec::new();
        {
            let mut used = lock(&self.permits);
            used.active.remove(&self.id);
            used.bytes = used.bytes.saturating_sub(self.size);
            while used.active.len() < MAX_ACTIVE_HOST_FETCHES {
                let Some(mut next) = used.queued.pop_front() else {
                    break;
                };
                let Some(tok) = next.token.take() else {
                    used.bytes = used.bytes.saturating_sub(next.bytes.len());
                    continue;
                };
                if next.live.upgrade().is_none() {
                    used.bytes = used.bytes.saturating_sub(next.bytes.len());
                    continue;
                };
                let next_alive = Arc::downgrade(&tok);
                used.active.insert(next.id, Some(tok));
                to_launch.push((next, next_alive));
            }
            self.inflight_count
                .store(live_flight_count(&used), std::sync::atomic::Ordering::Relaxed);
        }
        self.pipe.wake_ui();
        for (next, next_alive) in to_launch {
            spawn_host_fetch(
                next.id,
                next.bytes,
                next.network,
                next.live,
                next_alive,
                next.writer,
                Arc::clone(&self.permits),
                Arc::clone(&self.inflight_count),
                Arc::clone(&self.pipe),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_host_fetch(
    id: u64,
    bytes: Vec<u8>,
    network: Network,
    live: std::sync::Weak<()>,
    alive: std::sync::Weak<()>,
    writer: Writer,
    permits: Arc<Mutex<Flights>>,
    inflight_count: Arc<std::sync::atomic::AtomicU16>,
    pipe: Arc<Pipe>,
) {
    let size = bytes.len();
    let progress_writer = writer.clone();
    let flight_guard = FlightGuard {
        id,
        size,
        permits,
        inflight_count,
        pipe,
    };
    ferrum_net::dispatch_http(
        move || {
            if live.upgrade().is_none() {
                return Err("Navigation cancelled".into());
            }
            network
                .with_request_lifetime(live.clone(), alive.clone())
                .fetch_streaming(
                    &bytes,
                    Arc::new(move |part| {
                        live.upgrade().is_some()
                            && alive.upgrade().is_some()
                            && Packet::new(PROGRESS, id, &part)
                                .and_then(|packet| write_packet(&progress_writer, packet))
                                .is_ok()
                    }),
                )
        },
        move |response| {
            let _guard = flight_guard;
            let payload = Packet::new(REPLY, id, &response).or_else(|_| {
                let error =
                    Err::<HttpResponse, _>(String::from("NetworkError: response too large"));
                Packet::new(REPLY, id, &error)
            });
            if let Ok(packet) = payload {
                let _ = write_packet(&writer, packet);
            }
        },
    );
}

fn next_child_net_epoch_id() -> u32 {
    static NEXT_EPOCH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    NEXT_EPOCH
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        .max(1)
}

/// State of a single document renderer process. It is created after
/// `sandbox::spawn` and dropped when the process stops; it owns the document's
/// network authorization, sockets, channels, in-flight fetches, SHM registry
/// view, surface buffers and its broker-side view of `Pipe`. Tab-lifetime
/// state is reachable only through `session` (`SharedSession`), so dropping
/// `Host` on a document switch never discards it.
///
/// T029-1 parking: a parked process keeps its `Host` and broker thread alive
/// in the supervisor. The broker switches to a drained stdout loop that
/// discards packets by tag without locking the shared session, while the
/// supervisor starts another document process. Resuming returns that process
/// to normal dispatch without changing this split.
struct Host {
    pipe: Arc<Pipe>,
    gate: Gate,
    writer: Writer,
    // Handle to tab-lifetime state owned by `launch`; the broker locks it only
    // at explicit packet boundaries (status, CALL services, hand-off).
    session: SharedSession,
    http: HttpClient,
    current: Document,
    sockets: Sockets,
    channels: ChannelBroker,
    inflight: Arc<Mutex<Flights>>,
    inflight_count: Arc<std::sync::atomic::AtomicU16>,
    shm: Arc<Mutex<ShmRegistry>>,
    surface: Frame,
    surface_seq: u64,
    prev_ranges: Vec<(u32, u32)>,
    scratch: Vec<u8>,
    last_save: Instant,
    // One owner per renderer process. Drop removes just its live bytes,
    // including on a crash, while the session's input counter persists.
    segments: ferrum_net::cache::SegmentCounter,
    segment_input: u64,
    segment_live: usize,
}

impl Host {
    fn handoff(&self, nav: Navigation) -> io::Result<Vec<u8>> {
        if self.pipe.replace_document(nav, None) {
            Err(io::Error::from(io::ErrorKind::Interrupted))
        } else {
            false.encode()
        }
    }
    fn begin(&mut self, data: &[u8]) -> io::Result<Vec<u8>> {
        let begin = Begin::decode(data)?;
        let updated_name = begin
            .window_name
            .as_deref()
            .filter(|n| !n.is_empty() && n.len() <= 4096)
            .map(str::to_owned);
        let address = lock(&self.session).history.address().clone();
        let nav = lock(&self.gate).from_page(begin, &self.current.network, &address);
        match nav {
            Some(next) => {
                {
                    let mut session = lock(&self.session);
                    session.popup.window_name = updated_name;
                }
                self.handoff(next)
            }
            None => false.encode(),
        }
    }
    fn fetch(&self, id: u64, bytes: Vec<u8>) -> io::Result<()> {
        let doc = &self.current;
        let network = doc.network.clone();
        let live = Arc::downgrade(&doc.alive);
        let writer = self.writer.clone();
        let permits = self.inflight.clone();
        let size = bytes.len();
        let alive = {
            let mut used = lock(&permits);
            if used.active.contains_key(&id) || used.queued.iter().any(|q| q.id == id) {
                return Err(ipc::invalid());
            }
            if used.bytes.saturating_add(size) > MAX_HOST_FETCH_BYTES
                || used.queued.len() >= MAX_QUEUED_HOST_FETCHES
            {
                drop(used);
                let error =
                    Err::<HttpResponse, _>(String::from("NetworkError: too many pending requests"));
                return write_packet(&writer, Packet::new(REPLY, id, &error)?);
            }
            let token = Arc::new(());
            if used.active.len() >= MAX_ACTIVE_HOST_FETCHES {
                used.bytes += size;
                used.queued.push_back(QueuedFetch {
                    id,
                    bytes,
                    network,
                    live,
                    writer,
                    token: Some(token),
                });
                self.inflight_count
                    .store(live_flight_count(&used), std::sync::atomic::Ordering::Relaxed);
                drop(used);
                self.pipe.wake_ui();
                return Ok(());
            }
            let alive = Arc::downgrade(&token);
            used.active.insert(id, Some(token));
            used.bytes += size;
            self.inflight_count
                .store(live_flight_count(&used), std::sync::atomic::Ordering::Relaxed);
            alive
        };
        self.pipe.wake_ui();
        spawn_host_fetch(
            id,
            bytes,
            network,
            live,
            alive,
            writer,
            permits,
            Arc::clone(&self.inflight_count),
            Arc::clone(&self.pipe),
        );
        Ok(())
    }
    fn service(&mut self, mut packet: Packet) -> io::Result<()> {
        let tag = Service::decode(&[packet.bytes.pop().ok_or_else(ipc::invalid)?])?;
        let data = &packet.bytes;
        let reply = match tag {
            Service::Begin => self.begin(data)?,
            Service::Http => return self.fetch(packet.id, packet.bytes),
            Service::History => {
                let version = lock(&self.gate).version;
                let (reply, next) = {
                    let mut session = lock(&self.session);
                    session.history.handle(data, &self.current.network, version)?
                };
                if let Some(next) = next {
                    self.handoff(next)?
                } else {
                    reply
                }
            }
            _ => {
                let opaque_sandbox = lock(&self.session)
                    .popup
                    .sandbox
                    .is_some_and(|sb| !sb.allow_same_origin);
                let current = &mut self.current;
                let net = &current.network;
                match tag {
                    Service::Cookie => {
                        if opaque_sandbox {
                            return Err(ipc::invalid());
                        }
                        net.cookie(data)?
                    }
                    Service::Socket => self.sockets.handle(net, data)?,
                    Service::Indexed => {
                        if opaque_sandbox {
                            return Err(ipc::invalid());
                        }
                        let mut session = lock(&self.session);
                        let Session { storage, profile, .. } = &mut *session;
                        storage.indexed(&profile.origin_storage, net, data)?
                    }
                    Service::Storage => {
                        if opaque_sandbox {
                            return Err(ipc::invalid());
                        }
                        let mut session = lock(&self.session);
                        let Session { storage, profile, popup, .. } = &mut *session;
                        let blank_origin = (!opaque_sandbox)
                            .then(|| popup.creator_origin.as_deref())
                            .flatten();
                        let reply = storage.handle_with_blank_origin(
                            &profile.origin_storage,
                            net,
                            blank_origin,
                            data,
                        )?;
                        if self.last_save.elapsed() >= Duration::from_millis(800) {
                            profile.flush_local_storage();
                            self.last_save = Instant::now();
                        }
                        reply
                    }
                    Service::Channel => {
                        if opaque_sandbox {
                            return Err(ipc::invalid());
                        }
                        let session = lock(&self.session);
                        self.channels
                            .handle(&session.profile.channels, net, data)?
                    }
                    Service::Internal => {
                        let (id, url, dark) = <(u64, Url, bool)>::decode(data)?;
                        if net.document != id || current.internal.as_ref() != Some(&url) {
                            return Err(ipc::invalid());
                        }
                        let mut session = lock(&self.session);
                        session.profile.refresh_internal_pages();
                        generate_internal_page(
                            &url.to_string(),
                            url.opaque.as_deref().unwrap_or("home"),
                            &session.profile,
                            &self.http,
                            dark,
                        )
                        .encode()?
                    }
                    Service::Visit => {
                        let (id, title, url) = <(u64, String, Url)>::decode(data)?;
                        let ok = net.document == id
                            && !current.visited
                            && net.top() == url
                            && title.len() <= 16384;
                        if ok {
                            current.visited = true;
                            let address = url.to_string();
                            if address.len() <= 64 * 1024 {
                                lock(&self.session).profile.record_visit(&title, &address);
                            }
                        }
                        ok.encode()?
                    }
                    Service::Gamepad => {
                        let request = ferrum_platform::gamepad::Request::decode(data)?;
                        // The UI can lose focus before the next Work is dispatched.
                        let active = {
                            let state = self.pipe.lock();
                            !state.closed && state.next_document.is_none()
                                && state.view.visible && state.view.focused
                        };
                        lock(&self.gate).gamepad(net, request, active).encode()?
                    }
                    Service::Clipboard => {
                        let (id, value) = <(u64, Option<String>)>::decode(data)?;
                        let text = if id == net.document {
                            lock(&self.gate).clipboard(value)
                        } else {
                            None
                        };
                        text.encode()?
                    }
                    Service::Attachment => {
                        let id = u64::decode(data)?;
                        let record = if id == net.document {
                            net.attachment().and_then(|a| {
                                lock(&self.session).profile.save_download(
                                    &a.filename,
                                    &a.url.to_string(),
                                    &a.data,
                                )
                            })
                        } else {
                            None
                        };
                        record.encode()?
                    }
                    _ => return Err(ipc::invalid()),
                }
            }
        };
        write_packet(
            &self.writer,
            Packet {
                tag: REPLY,
                id: packet.id,
                bytes: reply,
            },
        )
    }
    fn materialize_video(&self, vw: VideoOverlayWire) -> io::Result<VideoLayer> {
        if !(1..=4096).contains(&vw.width)
            || !(1..=4096).contains(&vw.height)
            || vw.stride_y < vw.width
            || vw.stride_uv < vw.width.div_ceil(2).saturating_mul(2)
        {
            return Err(ipc::invalid());
        }
        let min_y = (vw.stride_y as usize)
            .checked_mul(vw.height as usize)
            .ok_or_else(ipc::invalid)?;
        let min_uv = (vw.stride_uv as usize)
            .checked_mul(vw.height.div_ceil(2) as usize)
            .ok_or_else(ipc::invalid)?;
        let planes = if let Some(vref) = vw.shm {
            let Some(region) = lock(&self.shm).get_video(vref.shm_id) else {
                return Err(ipc::invalid());
            };
            let y_len = vref.y_len as usize;
            let uv_off = vref.uv_offset as usize;
            let uv_len = vref.uv_len as usize;
            let end = uv_off.checked_add(uv_len).ok_or_else(ipc::invalid)?;
            if (vref.slot as usize) >= region.slot_count()
                || y_len < min_y
                || uv_len < min_uv
                || y_len > region.slot_bytes()
                || end > region.slot_bytes()
            {
                return Err(ipc::invalid());
            }
            let lease = Arc::new(ShmLease::new(
                region,
                SHM_KIND_VIDEO,
                vref.shm_id,
                vref.slot,
                Arc::downgrade(&self.pipe),
            ));
            VideoPlanes::Shm {
                lease,
                width: vw.width,
                height: vw.height,
                stride_y: vw.stride_y,
                stride_uv: vw.stride_uv,
                y_len,
                uv_offset: uv_off,
                uv_len,
                bt709: vw.bt709,
                full_range: vw.full_range,
                serial: vw.serial,
            }
        } else {
            let uv_off = vw.inline_uv_offset as usize;
            let end = uv_off.checked_add(min_uv).ok_or_else(ipc::invalid)?;
            if vw.inline_data.len() > MAX_VIDEO_SHM_SLOT
                || min_y > vw.inline_data.len()
                || end > vw.inline_data.len()
            {
                return Err(ipc::invalid());
            }
            VideoPlanes::Owned(ferrum_platform::Nv12Frame {
                width: vw.width,
                height: vw.height,
                stride_y: vw.stride_y,
                stride_uv: vw.stride_uv,
                uv_offset: uv_off,
                bt709: vw.bt709,
                full_range: vw.full_range,
                serial: vw.serial,
                data: Arc::from(vw.inline_data),
            })
        };
        Ok(VideoLayer {
            dst_rect: vw.dst_rect,
            clip_rect: vw.clip_rect,
            planes,
        })
    }

    fn direct_video(&mut self, packet: Packet) -> io::Result<()> {
        let pkt = DirectVideoPacket::decode(&packet.bytes)?;
        if pkt.request_video_shm_bytes > 0 {
            let clamped = pkt.request_video_shm_bytes.min(MAX_VIDEO_SHM_SLOT as u32);
            self.pipe.request_video_shm(clamped);
        }
        // Materialize SHM lease unconditionally so any early return releases the slot cleanly.
        let layer = self.materialize_video(pkt.video)?;
        if packet.id != self.pipe.interrupt.version() {
            drop(layer);
            return Ok(());
        }
        let mut dropped_video: Option<Option<VideoLayer>> = None;
        let mut rejected_layer: Option<VideoLayer> = None;
        let should_wake = {
            let mut state = self.pipe.lock();
            if state.closed
                || state.next_document.is_some()
                || packet.id != self.pipe.interrupt.version()
            {
                rejected_layer = Some(layer);
                false
            } else {
                dropped_video = state.output.video.replace(Some(layer));
                true
            }
        };
        drop(dropped_video);
        drop(rejected_layer);
        if should_wake {
            self.pipe.wake_ui();
        }
        Ok(())
    }

    fn update(&mut self, packet: Packet, stream: &mut File) -> io::Result<()> {
        let mut update = Update::decode(&packet.bytes)?;
        if update.request_video_shm_bytes > 0 {
            let clamped = update.request_video_shm_bytes.min(MAX_VIDEO_SHM_SLOT as u32);
            self.pipe.request_video_shm(clamped);
        }

        let frame_shm_ref = update.frame_shm.take();
        let frame_delta = update.delta.take();
        let video_wire = update.video.take();

        if frame_shm_ref.is_some() && frame_delta.is_some() {
            return Err(ipc::invalid());
        }

        // Materialize SHM leases immediately so any early return releases slots cleanly.
        let shm_frame = if let Some(fref) = frame_shm_ref {
            let valid_spans = fref.dirty_spans.len() <= 8
                && fref
                    .dirty_spans
                    .iter()
                    .all(|&(y0, y1)| y0 <= y1 && y1 <= fref.h);
            let (sx, sy, sw, sh) = fref.shift_rect;
            let valid_shift = if fref.shift_dy == 0 {
                true
            } else {
                sw > 0
                    && sh > 0
                    && sx.checked_add(sw).is_some_and(|x1| x1 <= fref.w)
                    && sy.checked_add(sh).is_some_and(|y1| y1 <= fref.h)
                    && fref.shift_dy.unsigned_abs() < sh
            };
            if !lock(&self.gate).accepts_size(fref.w, fref.h)
                || fref.dirty_y0 > fref.dirty_y1
                || fref.dirty_y1 > fref.h
                || !valid_spans
                || !valid_shift
                || fref.video_shift_y.unsigned_abs() > fref.h
                || (fref.partial_only && fref.video_shift_y != 0)
                || (fref.partial_only && (fref.base_seq == 0 || fref.seq <= fref.base_seq))
            {
                return Err(ipc::invalid());
            }
            let Some(region) = lock(&self.shm).get_frame(fref.shm_id) else {
                return Err(ipc::invalid());
            };
            let byte_len = (fref.w as usize)
                .checked_mul(fref.h as usize)
                .and_then(|n| n.checked_mul(4))
                .ok_or_else(ipc::invalid)?;
            if (fref.slot as usize) >= region.slot_count() || byte_len > region.slot_bytes() {
                return Err(ipc::invalid());
            }
            let lease = ShmLease::new(
                region,
                SHM_KIND_FRAME,
                fref.shm_id,
                fref.slot,
                Arc::downgrade(&self.pipe),
            );
            Some((lease, fref))
        } else {
            None
        };

        let materialized_video: Option<Option<VideoLayer>> = match video_wire {
            None => None,
            Some(None) => Some(None),
            Some(Some(vw)) => Some(Some(self.materialize_video(vw)?)),
        };

        if let Some(delta) = &frame_delta {
            if !lock(&self.gate).accepts_size(delta.w, delta.h) {
                return Err(ipc::invalid());
            }
            let resized = (self.surface.w, self.surface.h) != (delta.w, delta.h);
            delta.receive(&mut self.surface, stream, &mut self.scratch)?;
            self.surface_seq = self.surface_seq.wrapping_add(1).max(1);
            if resized {
                self.prev_ranges.clear();
            }
        }
        let save_ranges = |prev_ranges: &mut Vec<(u32, u32)>, delta: Option<&surface::Delta>| {
            if let Some(d) = delta {
                prev_ranges.clear();
                prev_ranges.extend_from_slice(d.ranges());
            }
        };
        if packet.id != self.pipe.interrupt.version() {
            save_ranges(&mut self.prev_ranges, frame_delta.as_ref());
            return Ok(());
        }
        let doc = &self.current;
        if let Some(status) = &mut update.status {
            let mut session = lock(&self.session);
            if status.url != *session.history.address() {
                drop(session);
                save_ranges(&mut self.prev_ranges, frame_delta.as_ref());
                return Ok(());
            }
            session.history.status(status);
            if (0.1..=10.).contains(&status.zoom) {
                session.zoom = status.zoom;
            }
            session.popup.window_name = status
                .window_name
                .as_deref()
                .filter(|n| !n.is_empty() && n.len() <= 4096)
                .map(str::to_owned);
        }
        if !lock(&self.gate).validate(&mut update, &doc.network, &doc.requested) {
            save_ranges(&mut self.prev_ranges, frame_delta.as_ref());
            return Ok(());
        }
        let (live, total) = update.segments;
        if (shm_frame.is_some() || frame_delta.is_some()) && update.status.is_none() {
            return Err(ipc::invalid());
        }
        let mut other = update.checked(doc.network.document)?;
        if self.segment_live != live || self.segment_input != total {
            // Counters are informational. Never use a child-supplied size to
            // allocate buffers or count implausible/backwards reports.
            const MAX: u64 = 3 << 30;
            if let Some(delta) = total.checked_sub(self.segment_input)
                && delta <= MAX
                && live as u64 <= total.min(MAX)
            {
                self.segments.update(live, delta as usize);
                self.segment_input = total;
                self.segment_live = live;
            }
        }
        if let Some((lease, fref)) = shm_frame {
            self.surface_seq = if fref.seq > 0 {
                fref.seq
            } else {
                self.surface_seq.wrapping_add(1).max(1)
            };
            let scroll_shift = (fref.shift_dy != 0).then(|| ferrum_platform::GpuScrollShift {
                rect: ferrum_platform::PixelBox {
                    x: fref.shift_rect.0,
                    y: fref.shift_rect.1,
                    width: fref.shift_rect.2,
                    height: fref.shift_rect.3,
                },
                dy: fref.shift_dy,
            });
            let mut frame = Frame::from_shm_damage(
                lease,
                fref.w,
                fref.h,
                self.surface_seq,
                fref.base_seq,
                fref.partial_only,
                scroll_shift,
                fref.dirty_spans,
                fref.dirty_y0,
                fref.dirty_y1,
            );
            frame.video_shift_y = fref.video_shift_y;
            if fref.partial_only {
                other.deltas.push_back(frame);
            } else {
                other.frame = Some(frame);
            }
        } else if let Some(delta) = &frame_delta {
            // Pipe fallback path: no window state lock is held during IPC or pixel copy.
            let (mut pixels, spare_meta) = {
                let mut state = self.pipe.lock();
                (
                    std::mem::take(&mut state.spare),
                    std::mem::take(&mut state.spare_meta),
                )
            };
            delta.copy_dirty_to(
                &self.surface,
                self.surface_seq,
                &self.prev_ranges,
                &mut pixels,
                spare_meta,
            );
            let (dy0, dy1) = delta.dirty_row_bounds();
            other.frame = Some(Frame::from_owned_dirty(
                self.surface.w,
                self.surface.h,
                pixels,
                self.surface_seq,
                dy0,
                dy1,
            ));
        }
        other.video = materialized_video;
        save_ranges(&mut self.prev_ranges, frame_delta.as_ref());

        // Hold displaced SHM leases outside `self.pipe.lock()` so `ShmLease::drop`
        // never re-enters the same mutex!
        let mut dropped_frames: Vec<Frame> = Vec::new();
        let mut dropped_video: Option<Option<VideoLayer>> = None;
        let mut rejected_other: Option<Output> = None;
        let should_wake = {
            let mut state = self.pipe.lock();
            if state.closed
                || state.next_document.is_some()
                || packet.id != self.pipe.interrupt.version()
            {
                rejected_other = Some(other);
                false
            } else if other.ack > state.serial {
                rejected_other = Some(other);
                drop(state);
                drop(rejected_other);
                return Err(ipc::invalid());
            } else {
                let interesting = other.frame.is_some()
                    || !other.deltas.is_empty()
                    || other.video.is_some()
                    || other.status.is_some()
                    || other.icon.is_some()
                    || other.pointer.is_some()
                    || other.context.is_some()
                    || other.inspector.is_some()
                    || !other.opened.is_empty()
                    || !other.popup_ops.is_empty();
                let (old_frames, old_video) = state.output.merge(other);
                dropped_frames = old_frames;
                dropped_video = old_video;
                interesting
            }
        };
        for old in dropped_frames {
            let (seq, w, h) = (old.seq, old.w, old.h);
            if let Some(pixels) = old.into_owned_pixels() {
                let mut state = self.pipe.lock();
                state.spare_meta = (seq, w, h);
                state.spare = pixels;
            }
        }
        drop(dropped_video);
        drop(rejected_other);
        if should_wake {
            self.pipe.wake_ui();
        }
        Ok(())
    }
    fn receive(&mut self, mut input: File, pid: u32) -> io::Result<()> {
        let first = Packet::receive(&mut input)?;
        if first.tag != HELLO || u32::decode(&first.bytes)? != pid {
            return Err(ipc::invalid());
        }
        self.pipe.lock().starting = None;
        loop {
            let message = Packet::receive(&mut input)?;
            match message.tag {
                UPDATE => self.update(message, &mut input)?,
                VIDEO_FRAME => self.direct_video(message)?,
                CALL => self.service(message)?,
                ABANDON if message.bytes.is_empty() => {
                    let changed = {
                        let mut used = lock(&self.inflight);
                        if let Some(token) = used.active.get_mut(&message.id)
                            && token.take().is_some()
                        {
                            let live = live_flight_count(&used);
                            self.inflight_count
                                .store(live, std::sync::atomic::Ordering::Relaxed);
                            true
                        } else if let Some(pos) = used.queued.iter().position(|q| q.id == message.id)
                            && let Some(removed) = used.queued.remove(pos)
                        {
                            used.bytes = used.bytes.saturating_sub(removed.bytes.len());
                            let live = live_flight_count(&used);
                            self.inflight_count
                                .store(live, std::sync::atomic::Ordering::Relaxed);
                            true
                        } else {
                            false
                        }
                    };
                    if changed {
                        self.pipe.wake_ui();
                    }
                }
                _ => return Err(ipc::invalid()),
            }
        }
    }
}
// Request a hand-off on the tab's supervisor. No IPC or wait occurs on
// the native window thread, including when the old page is unresponsive.
impl Pipe {
    fn replace_document(&self, next: Navigation, tail: Option<VecDeque<Input>>) -> bool {
        let old_output = {
            let mut state = self.lock();
            if state.closed || state.next_document.is_some() || next.version != self.interrupt.version()
            {
                return false;
            }
            state.next_document = Some(next);
            if let Some(mut tail) = tail {
                tail.append(&mut state.input);
                state.input = tail;
            } else {
                // Unconsumed input belongs to the outgoing page.
                state.input.clear();
            }
            state.tick = true;
            state.shm_releases.clear();
            state.video_gaps.clear();
            state.request_video_shm_bytes = 0;
            let old_out = std::mem::take(&mut state.output);
            state.starting = None;
            if let Some(process) = state.process.take().and_then(|p| p.upgrade()) {
                process.stop();
            }
            self.wake.notify_one();
            old_out
        };
        drop(old_output);
        true
    }
}

/// Tab-lifetime state: it survives every document replacement because the
/// supervisor (`launch`) owns it and hands each document only a shared handle.
/// The broker thread locks it only at explicit packet boundaries (status
/// application, `History`/`CALL` services, hand-off), never while holding
/// `pipe.state`, the gate, the writer or a process handle. The supervisor
/// touches it only before spawn and after join, so the lock is uncontended
/// while a document runs. A request channel to the supervisor was rejected:
/// handlers need their reply in the same packet turn and a round-trip would
/// reorder status application against the output the UI receives.
struct Session {
    profile: BrowserStorage,
    storage: StorageBroker,
    history: session::Ledger,
    zoom: f32,
    user_activated: bool,
    popup: TabPopupInit,
    /// Ephemeral base range handed to the current document process.
    document_ephemeral_base: u64,
}
impl Session {
    /// Allocates a fresh ephemeral base range for the next document process,
    /// owned by this tab's UI-process token. Every document process gets its
    /// own base (a reload spawns a new process), so ranges of previous
    /// processes never collide with the new one. The previous document's
    /// ephemeral artifacts are released before the new process starts.
    ///
    /// The base is a range the renderer draws per-iframe scopes from
    /// (`base | offset`); the renderer reports those concrete scopes in
    /// `Status.cache_scopes` (L1-only release path), while this range is what
    /// releases their L2 host blobs when the document process ends.
    fn allocate_ephemeral_scope_base(&mut self) -> u64 {
        let owner = self.profile.ephemeral_owner;
        if self.document_ephemeral_base != 0 {
            crate::resource_cache_host::release_ephemeral_base(self.document_ephemeral_base);
        }
        let base = crate::resource_cache_host::allocate_ephemeral_scope_base(owner);
        self.document_ephemeral_base = base;
        base
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        if self.document_ephemeral_base != 0 {
            crate::resource_cache_host::release_ephemeral_base(self.document_ephemeral_base);
        }
        self.profile.flush_local_storage();
    }
}
// One handle per `launch`; each document's broker thread receives a clone
// and never takes ownership of the state itself.
type SharedSession = Arc<Mutex<Session>>;

fn initial_command(input: &mut VecDeque<Input>, version: u64) -> Option<Navigation> {
    if !matches!(input.front(), Some(Input::Task(Command::Navigate(..)))) {
        return None;
    }
    let Some(Input::Task(Command::Navigate(req, push, blank_creator))) = input.pop_front() else {
        unreachable!()
    };
    Some(Navigation {
        request: *req,
        push,
        traversal: None,
        version,
        blank_creator,
    })
}

fn work_activates_media(work: &Work) -> bool {
    if !(work.view.visible && work.view.focused) {
        return false;
    }
    work.input.iter().any(|input| match input {
        Input::Task(Command::MouseDown(_, MouseButton::Left, ..)) => true,
        Input::Task(Command::KeyDown(key, _, _, mods, _)) => {
            !mods.ctrl && !mods.alt && *key != Key::Escape
        }
        _ => false,
    })
}

pub(super) fn launch(
    pipe: Arc<Pipe>,
    http: HttpClient,
    profile: BrowserStorage,
    mut init: Init,
    session_storage: ferrum_js::StorageNamespace,
) -> io::Result<()> {
    let Some(mut work) = pipe.work() else {
        return Ok(());
    };
    let mut next = initial_command(&mut work.input, work.version).unwrap_or_else(|| Navigation {
        request: HttpRequest::get(init.url.clone()),
        push: true,
        traversal: None,
        version: work.version,
        blank_creator: (init.popup.creator_base_url.is_some()
            || init.popup.creator_origin.is_some())
        .then(|| crate::tab::BlankCreator {
            base_url: init.popup.creator_base_url.clone(),
            origin: init.popup.creator_origin.clone(),
        }),
    });
    // Tab-lifetime state is owned here, by the supervisor, and shared with
    // each document process through `SharedSession`.
    let session: SharedSession = Arc::new(Mutex::new(Session {
        profile,
        storage: StorageBroker::with_session(session_storage),
        history: session::Ledger::default(),
        zoom: init.zoom,
        user_activated: init.user_activated,
        popup: init.popup.clone(),
        document_ephemeral_base: 0,
    }));
    loop {
        if pipe.lock().closed {
            return Ok(());
        }
        {
            let mut state = lock(&session);
            init.seed = state.history.start(&mut next, init.tab);
            init.url = next.request.url.clone();
            init.zoom = state.zoom;
            init.view = work.view;
            init.user_activated = state.user_activated;
            if next.request.url.scheme == "about"
                && next.request.url.opaque.as_deref() == Some("blank")
                && state.popup.sandbox.is_none_or(|sb| sb.allow_same_origin)
            {
                if let Some(creator) = next.blank_creator.take() {
                    state.popup.creator_base_url = creator.base_url;
                    state.popup.creator_origin = creator.origin;
                } else {
                    state.popup.creator_base_url = None;
                    state.popup.creator_origin = None;
                }
            } else {
                state.popup.creator_base_url = None;
                state.popup.creator_origin = None;
            }
            init.popup = state.popup.clone();
        }
        init.net_epoch_id = next_child_net_epoch_id();
        init.net_clock_base_ms = crate::tab::net_now_ms();
        {
            let mut state = lock(&session);
            init.resource_cache_scope = state.profile.resource_cache_scope();
            // Each document process gets its own ephemeral range, owned by
            // this tab; opaque frames inside it derive scopes as
            // `base | offset`.
            init.ephemeral_scope_base = state.allocate_ephemeral_scope_base();
        }
        // Do not expose the previous URL, a form's body or the addresses
        // behind the Back/Forward buttons to this fresh process.
        let initial_blank = (init.popup.creator_base_url.is_some()
            || init.popup.creator_origin.is_some())
        .then(|| crate::tab::BlankCreator {
            base_url: init.popup.creator_base_url.clone(),
            origin: init.popup.creator_origin.clone(),
        });
        work.input.push_front(Input::Task(Command::Navigate(
            Box::new(HttpRequest::get(init.url.clone())),
            false,
            initial_blank,
        )));
        if !run_document(&pipe, &http, Arc::clone(&session), &init, next.request, work)? {
            return Ok(());
        }
        {
            let mut state = lock(&session);
            state.storage.navigate();
            state.profile.flush_local_storage();
        }
        let mut state = pipe.lock();
        if state.closed {
            return Ok(());
        }
        let version = pipe.interrupt.version();
        next = state.next_document.take().ok_or_else(ipc::invalid)?;
        if let Some(newer) = initial_command(&mut state.input, version) {
            next = newer;
        }
        work = Work {
            version,
            serial: state.serial,
            force_full_paint: std::mem::take(&mut state.force_full_paint),
            view: state.view,
            input: std::mem::take(&mut state.input),
            video_gaps: Vec::new(),
        };
        state.tick = false;
    }
}

// Runs one document process until it is replaced or exits. `SharedSession`
// outlives the call; the broker thread returns only its receive result and the
// supervisor reads the exit code from `job` afterwards.
fn run_document(
    pipe: &Arc<Pipe>,
    http: &HttpClient,
    session: SharedSession,
    init: &Init,
    request: HttpRequest,
    first: Work,
) -> io::Result<bool> {
    let memory_limit = usize::try_from(crate::tab::tab_memory_limit_bytes()).unwrap_or(usize::MAX);
    let child = sandbox::spawn(memory_limit)?;
    let pid = child.process.id();
    let job = Arc::new(child.process);
    let inflight_count = Arc::new(std::sync::atomic::AtomicU16::new(0));
    {
        let mut state = pipe.lock();
        if state.closed {
            return Ok(false);
        }
        state.process = Some(Arc::downgrade(&job));
        state.broker_inflight = Some(Arc::clone(&inflight_count));
        state.starting = Some(Instant::now());
    }
    let gate: Gate = Arc::new(Mutex::new(Permissions::with_popup(&init.popup)));
    let writer = Arc::new(Mutex::new(child.send));
    let resource = if request.url.scheme == "view-source" {
        HttpRequest::get(Url::from_user_input(
            request.url.opaque.as_deref().unwrap_or("about:home"),
            &init.search_template,
        ))
    } else {
        request
    };
    let internal = (resource.url.scheme == "about").then(|| resource.url.clone());
    let main =
        matches!(resource.url.scheme.as_str(), "http" | "https" | "file").then_some(resource);
    let mut activated = lock(&session).user_activated;
    let mut opener_closed = false;
    let mut latest_host_names: Option<Vec<(String, bool)>> = None;
    let shm_reg: Arc<Mutex<ShmRegistry>> = Arc::default();
    let network = Network::new(
        http.clone(),
        init.tab,
        init.seed.generation,
        init.url.clone(),
        main,
    );
    let inherited_origin = {
        let state = lock(&session);
        (init.url.scheme == "about"
            && init.url.opaque.as_deref() == Some("blank")
            && state.popup.sandbox.is_none_or(|sb| sb.allow_same_origin))
        .then(|| state.popup.creator_origin.clone())
        .flatten()
    };
    if let Some(ref origin_str) = inherited_origin
        && let Ok(origin_url) = Url::parse(origin_str)
    {
        network.allow_inherited_origin(&origin_url);
    }
    let mut host = Host {
        pipe: pipe.clone(),
        gate: gate.clone(),
        writer: writer.clone(),
        // Keep the supervisor's handle for post-join updates; the broker
        // thread shares the same `SharedSession` while it runs.
        session: Arc::clone(&session),
        http: http.clone(),
        current: Document {
            network,
            requested: init.url.clone(),
            internal,
            alive: Arc::new(()),
            visited: false,
        },
        sockets: Sockets::default(),
        channels: ChannelBroker::default(),
        inflight: Arc::default(),
        inflight_count,
        shm: Arc::clone(&shm_reg),
        surface: Frame::default(),
        surface_seq: 0,
        prev_ranges: Vec::new(),
        scratch: Vec::new(),
        last_save: Instant::now(),
        segments: http.cache.track_segments(),
        segment_input: 0,
        segment_live: 0,
    };
    let reader = thread::Builder::new()
        .name(format!("Ferrum broker {}", init.tab))
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                host.receive(child.receive, pid)
            }))
            .unwrap_or_else(|_| Err(ipc::invalid()));
            {
                let mut used = lock(&host.inflight);
                while let Some(q) = used.queued.pop_front() {
                    used.bytes = used.bytes.saturating_sub(q.bytes.len());
                }
                host.inflight_count
                    .store(live_flight_count(&used), std::sync::atomic::Ordering::Relaxed);
            }
            {
                let mut state = host.pipe.lock();
                if !state.closed && state.next_document.is_none() {
                    state.failed = true;
                    drop(state);
                    host.pipe.stop();
                    host.pipe.wake_ui();
                }
            }
            // Only the process outcome returns to the supervisor; tab state
            // lives in `SharedSession` and is never handed back on EOF.
            result
        })?;
    let result = (|| {
        write_packet(&writer, Packet::new(INIT, 0, init)?)?;
        ensure_frame_shm(&shm_reg, &job, &writer, first.view.w, first.view.h);
        activated |= work_activates_media(&first);
        for item in &first.input {
            match item {
                Input::Task(Command::OpenerClosed(oid, ogen, pid))
                    if init.popup.opener == Some((*oid, *ogen, *pid)) =>
                {
                    opener_closed = true;
                }
                Input::Task(Command::SyncNamedWindows(names)) => {
                    latest_host_names = Some(names.clone());
                }
                _ => {}
            }
        }
        lock(&gate).observe(&first);
        write_packet(&writer, Packet::new(WORK, 0, &first)?)?;
        while let Some(ev) = pipe.next_supervisor_event() {
            for (kind, shm_id, slot) in ev.shm_releases {
                write_packet(
                    &writer,
                    Packet::new(SHM_RELEASE, 0, &ShmRelease { kind, shm_id, slot })?,
                )?;
            }
            if ev.request_video_shm_bytes > 0 {
                ensure_video_shm(&shm_reg, &job, &writer, ev.request_video_shm_bytes as usize);
            }
            if let Some(mut work) = ev.work {
                activated |= work_activates_media(&work);
                for item in &work.input {
                    match item {
                        Input::Task(Command::OpenerClosed(oid, ogen, pid))
                            if init.popup.opener == Some((*oid, *ogen, *pid)) =>
                        {
                            opener_closed = true;
                        }
                        Input::Task(Command::SyncNamedWindows(names)) => {
                            latest_host_names = Some(names.clone());
                        }
                        _ => {}
                    }
                }
                if let Some(Input::Task(Command::Navigate(req, push, _))) = work.input.front()
                    && !lock(&gate).retain_document(req, *push)
                {
                    let nav = initial_command(&mut work.input, work.version).unwrap();
                    if pipe.replace_document(nav, Some(work.input)) {
                        break;
                    }
                    continue;
                }
                ensure_frame_shm(&shm_reg, &job, &writer, work.view.w, work.view.h);
                lock(&gate).observe(&work);
                write_packet(&writer, Packet::new(WORK, 0, &work)?)?;
            }
        }
        Ok::<_, io::Error>(())
    })();
    {
        let mut state = pipe.lock();
        if state.next_document.is_none() && !state.closed {
            state.failed = true;
            drop(state);
            pipe.stop();
        }
    }
    let read = reader.join().map_err(|_| ipc::invalid())?;
    {
        let mut state = lock(&session);
        state.user_activated |= activated;
        if opener_closed {
            state.popup.opener = None;
        }
        if let Some(names) = latest_host_names {
            state.popup.host_named_windows = names;
        }
    }
    let exit_code = job
        .wait(Duration::from_secs(1))
        .ok()
        .flatten()
        .or_else(|| job.exit_code().ok().flatten());
    let state = pipe.lock();
    if state.failed {
        let err = match read.and(result) {
            Err(e) => e,
            Ok(()) => ipc::invalid(),
        };
        let detail = match exit_code {
            Some(code) => format!("{err} (pid={pid}, exit_code={code} / 0x{code:08X})"),
            None => format!("{err} (pid={pid}, exit_code=unknown)"),
        };
        return Err(io::Error::new(err.kind(), detail));
    }
    Ok(!state.closed)
}
