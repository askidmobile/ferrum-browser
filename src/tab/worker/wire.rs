//! Tab process protocol. All UI inputs are browser-to-renderer only.
//! Replies contain render data, never native window or object handles.
use super::{surface::Delta, *};
use ferrum_layout::MediaAction;
use ferrum_platform::ipc::{self, Decoder, Encoder, Wire};
use ferrum_platform::{wire_enum, wire_fields};

pub(super) const HELLO: u8 = 1;
pub(super) const INIT: u8 = 2;
pub(super) const WORK: u8 = 3;
pub(super) const UPDATE: u8 = 4;
pub(super) const CALL: u8 = 5;
pub(super) const REPLY: u8 = 6;
pub(super) const CLOSE: u8 = 7;
pub(super) const PROGRESS: u8 = 8;
pub(super) const ABANDON: u8 = 9;
pub(super) const SHM_ATTACH: u8 = 10;
pub(super) const SHM_RELEASE: u8 = 11;
pub(super) const VIDEO_FRAME: u8 = 12;

pub(super) const SHM_KIND_FRAME: u8 = 0;
pub(super) const SHM_KIND_VIDEO: u8 = 1;

pub(super) struct ShmAttach {
    pub kind: u8,
    pub shm_id: u32,
    pub handle: u64,
    pub slot_bytes: u32,
    pub slot_count: u8,
}
wire_fields!(ShmAttach {
    kind,
    shm_id,
    handle,
    slot_bytes,
    slot_count
});

pub(super) struct ShmRelease {
    pub kind: u8,
    pub shm_id: u32,
    pub slot: u8,
}
wire_fields!(ShmRelease { kind, shm_id, slot });

#[derive(Clone, Debug)]
pub(super) struct ShmFrameRef {
    pub shm_id: u32,
    pub slot: u8,
    pub w: u32,
    pub h: u32,
    pub seq: u64,
    pub base_seq: u64,
    pub partial_only: bool,
    pub shift_rect: (u32, u32, u32, u32),
    pub shift_dy: i32,
    pub video_shift_y: i32,
    pub dirty_spans: Vec<(u32, u32)>,
    pub dirty_y0: u32,
    pub dirty_y1: u32,
}
wire_fields!(ShmFrameRef {
    shm_id,
    slot,
    w,
    h,
    seq,
    base_seq,
    partial_only,
    shift_rect,
    shift_dy,
    video_shift_y,
    dirty_spans,
    dirty_y0,
    dirty_y1
});

#[derive(Clone, Debug)]
pub(super) struct ShmVideoRef {
    pub shm_id: u32,
    pub slot: u8,
    pub y_len: u32,
    pub uv_offset: u32,
    pub uv_len: u32,
}
wire_fields!(ShmVideoRef {
    shm_id,
    slot,
    y_len,
    uv_offset,
    uv_len
});

#[derive(Clone, Debug)]
pub(super) struct VideoOverlayWire {
    pub dst_rect: Rect,
    pub clip_rect: Rect,
    pub width: u32,
    pub height: u32,
    pub stride_y: u32,
    pub stride_uv: u32,
    pub bt709: bool,
    pub full_range: bool,
    pub serial: u64,
    pub shm: Option<ShmVideoRef>,
    pub inline_uv_offset: u32,
    pub inline_data: Vec<u8>,
}
wire_fields!(VideoOverlayWire {
    dst_rect,
    clip_rect,
    width,
    height,
    stride_y,
    stride_uv,
    bt709,
    full_range,
    serial,
    shm,
    inline_uv_offset,
    inline_data
});

/// Out-of-band direct NV12 video frame pumped straight from `ferrum-media` to
/// the broker D3D11 compositor without waiting for the JS/layout/paint thread.
pub(super) struct DirectVideoPacket {
    pub video: VideoOverlayWire,
    pub request_video_shm_bytes: u32,
}
wire_fields!(DirectVideoPacket {
    video,
    request_video_shm_bytes
});

pub(super) struct Init {
    pub tab: u32,
    pub url: Url,
    pub view: View,
    pub js: bool,
    pub zoom: f32,
    pub seed: process::Seed,
    pub search_template: String,
    pub user_activated: bool,
    pub popup: TabPopupInit,
    pub net_epoch_id: u32,
    pub net_clock_base_ms: u64,
    /// Profile-scoped key for the shared processed-resource cache.
    pub resource_cache_scope: u64,
    /// Host-issued ephemeral base range for this document process; the
    /// renderer derives opaque-context scopes as `base | offset`.
    pub ephemeral_scope_base: u64,
}
wire_fields!(Init {
    tab,
    url,
    view,
    js,
    zoom,
    seed,
    search_template,
    user_activated,
    popup,
    net_epoch_id,
    net_clock_base_ms,
    resource_cache_scope,
    ephemeral_scope_base
});
wire_enum!(DevToolsTab{0=>Elements,1=>Console,2=>Network,3=>Performance,4=>Sources,5=>Application,6=>Accessibility});
wire_enum!(NetReqState{0=>Queued,1=>Pending,2=>Streaming,3=>Done,4=>Failed,5=>Canceled,6=>Opaque});
wire_enum!(NetInitiatorKind{
    0=>Document,1=>Style,2=>Script,3=>Module,4=>Fetch,5=>Xhr,6=>Beacon,
    7=>Image,8=>Font,9=>Media,10=>Worker,11=>Iframe,12=>Preload,13=>Other
});
wire_fields!(View {
    w,
    h,
    dark,
    reduced_motion,
    preserve_net_log,
    lang,
    caret,
    visible,
    focused,
    panel,
    gpu_video
});
wire_enum!(Input{0=>Task(command),1=>Move(view,x,y,mods),2=>Wheel(view,x,y,dx,dy,mods),3=>Scroll(y),4=>Leave});
wire_fields!(Work {
    view,
    input,
    video_gaps,
    version,
    serial,
    force_full_paint
});
wire_fields!(ContextReply { serial, allowed, node, link });
wire_fields!(Status {
    title,
    preferences_request,
    url,
    base,
    tls,
    version,
    from_cache,
    has_csp,
    generation,
    back,
    forward,
    back_same_doc,
    forward_same_doc,
    loading,
    busy,
    image_anim_delay_ms,
    height,
    scroll,
    zoom,
    focused,
    top_layer,
    link,
    selected,
    pointer_captured,
    matches,
    active_match,
    pending_doc_net,
    pending_bg_net,
    cum_js_us,
    cum_style_us,
    cum_layout_us,
    cum_paint_us,
    scroll_blit_hit,
    dirty_pixels_pct,
    telemetry_seq,
    renderer_epoch,
    window_name,
    cache_scopes
});
wire_fields!(NetLogEntry {
    id,
    state,
    kind,
    method,
    url,
    status,
    from_cache,
    content_type,
    size_bytes,
    encoded_body_size,
    transfer_size,
    started_ms,
    duration_ms,
    is_subframe
});
wire_fields!(PerfLongTask {
    at_ms,
    duration_us,
    stage,
    is_long_task,
    detail
});
wire_fields!(PerfSnapshot {
    js_eval_us,
    js_timers_us,
    js_raf_us,
    js_events_us,
    js_microtasks_obs_us,
    js_gc_us,
    style_us,
    layout_us,
    paint_us,
    scroll_blit_hit,
    scroll_blit_hit_pct,
    dirty_pixels_pct,
    gpu_nv12_active,
    style_recalcs,
    layout_passes,
    paint_passes,
    dom_nodes,
    styled_nodes,
    layout_boxes,
    decoded_images,
    active_subframes,
    active_workers,
    js_live_objects,
    js_heap_bytes,
    image_media_bytes,
    long_tasks
});
wire_fields!(crate::tab::inspector::SourceSummary {
    url,
    lines,
    has_source_map,
    preview
});
wire_fields!(crate::tab::inspector::BreakpointSummary {
    id,
    url,
    line,
    enabled,
    hit_count
});
wire_fields!(crate::tab::inspector::PauseSummary {
    reason,
    url,
    line,
    column,
    frames,
    scopes
});
wire_fields!(crate::tab::inspector::ApplicationSnapshot {
    origin,
    local_storage,
    session_storage,
    local_bytes,
    session_bytes,
    cookie_count,
    cookie_preview,
    indexed_db_bytes,
    cache_api_bytes,
    opfs_bytes
});
wire_fields!(crate::tab::inspector::A11ySummaryRow {
    depth,
    dom_node,
    role,
    name,
    states,
    bounds
});
wire_fields!(Inspector {
    rows,
    node,
    computed,
    console,
    network,
    network_collected,
    perf,
    sources,
    breakpoints,
    pause_state,
    application,
    a11y_rows
});
wire_fields!(crate::storage::DownloadItem {
    filename,
    url,
    size_bytes,
    saved_rel_path
});

impl Wire for Cursor {
    fn write(&self, out: &mut Encoder) -> ipc::Result<()> {
        self.x.write(out)?;
        self.y.write(out)?;
        self.icon.write(out)?;
        self.hit.is_some().write(out)?;
        if let Some(hit) = &self.hit {
            hit.node.0.write(out)?;
            hit.link_href.write(out)?;
            hit.link_node.map(|n| n.0).write(out)?;
            hit.form_input.map(|n| n.0).write(out)?;
            hit.cursor_pointer.write(out)?;
            match hit.media_action {
                None => 0u8.write(out)?,
                Some(MediaAction::PlayPause) => 1u8.write(out)?,
                Some(MediaAction::Mute) => 2u8.write(out)?,
                Some(MediaAction::Seek(t)) => {
                    3u8.write(out)?;
                    t.write(out)?;
                }
            }
            hit.offset_x.write(out)?;
            hit.offset_y.write(out)?;
        }
        Ok(())
    }
    fn read(d: &mut Decoder<'_>) -> ipc::Result<Self> {
        let x = d.read()?;
        let y = d.read()?;
        let icon = d.read()?;
        let hit = if d.read::<bool>()? {
            Some(HitResult {
                node: NodeId(d.read()?),
                link_href: d.read()?,
                link_node: d.read::<Option<usize>>()?.map(NodeId),
                form_input: d.read::<Option<usize>>()?.map(NodeId),
                cursor_pointer: d.read()?,
                media_action: match d.read::<u8>()? {
                    0 => None,
                    1 => Some(MediaAction::PlayPause),
                    2 => Some(MediaAction::Mute),
                    3 => {
                        let x = d.read::<f64>()?;
                        if !x.is_finite() {
                            return Err(ipc::invalid());
                        }
                        Some(MediaAction::Seek(x))
                    }
                    _ => return Err(ipc::invalid()),
                },
                offset_x: d.read()?,
                offset_y: d.read()?,
            })
        } else {
            None
        };
        Ok(Self { x, y, icon, hit })
    }
}
struct Icon {
    width: u32,
    height: u32,
    data: Vec<u8>,
}
wire_fields!(Icon {
    width,
    height,
    data
});

pub(super) struct Update {
    /// Renderer-wide live encoded bytes and cumulative MSE input bytes.
    /// A cumulative count survives a dropped frame or interrupted batch.
    pub segments: (usize, u64),
    pub status: Option<Status>,
    pub delta: Option<Delta>,
    pub frame_shm: Option<ShmFrameRef>,
    pub video: Option<Option<VideoOverlayWire>>,
    pub request_video_shm_bytes: u32,
    icon: Option<Option<Icon>>,
    pointer: Option<Cursor>,
    pub context: Option<ContextReply>,
    inspector: Option<Inspector>,
    pub opened: VecDeque<(ferrum_js::OpenTabRequest, bool)>,
    pub popup_ops: VecDeque<(u64, ferrum_js::PopupOp)>,
    pub ack: u64,
}
wire_fields!(Update {
    segments,
    status,
    delta,
    frame_shm,
    video,
    request_video_shm_bytes,
    icon,
    pointer,
    context,
    inspector,
    opened,
    popup_ops,
    ack
});
impl Update {
    pub fn from_output(
        out: Output,
        previous: Option<&Frame>,
        segments: (usize, u64),
        frame_shm: Option<ShmFrameRef>,
        video: Option<Option<VideoOverlayWire>>,
        request_video_shm_bytes: u32,
    ) -> (Self, Option<Frame>) {
        let delta = if frame_shm.is_some() {
            None
        } else {
            out.frame.as_ref().map(|f| Delta::between(f, previous))
        };
        let icon = out.icon.map(|o| {
            o.map(|i| Icon {
                width: i.width,
                height: i.height,
                data: i.data,
            })
        });
        (
            Self {
                segments,
                status: out.status,
                delta,
                frame_shm,
                video,
                request_video_shm_bytes,
                icon,
                pointer: out.pointer,
                context: out.context,
                inspector: out.inspector,
                opened: out
                    .opened
                    .into_iter()
                    .map(|(_, req, focus)| (req, focus))
                    .collect(),
                popup_ops: out
                    .popup_ops
                    .into_iter()
                    .map(|(_, seq, op)| (seq, op))
                    .collect(),
                ack: out.ack,
            },
            out.frame,
        )
    }
    pub fn checked(self, document_gen: u64) -> ipc::Result<Output> {
        if let Some(Some(icon)) = &self.icon
            && (icon.width == 0
                || icon.height == 0
                || icon.data.len() > 4 * 1024 * 1024
                || (icon.width as usize)
                    .saturating_mul(icon.height as usize)
                    .saturating_mul(4)
                    != icon.data.len())
        {
            return Err(ipc::invalid());
        }
        if let Some(panel) = &self.inspector
            && (panel.rows.len() > 320
                || panel.console.len() > 320
                || panel.network.len() > crate::tab::inspector::MAX_INSPECTOR_NET_ROWS
                || panel.network.iter().any(|e| {
                    e.method.len() > 96 || e.url.len() > 16384 || e.content_type.len() > 1024
                })
                || panel.perf.as_ref().is_some_and(|p| {
                    p.long_tasks.len() > ferrum_js::LONG_TASK_RING_CAP
                        || p.long_tasks.iter().any(|t| t.detail.len() > 512)
                })
                || panel.sources.len() > crate::tab::inspector::MAX_INSPECTOR_SOURCES
                || panel.breakpoints.len() > crate::tab::inspector::MAX_INSPECTOR_BREAKPOINTS
                || panel.application.as_ref().is_some_and(|a| {
                    a.local_storage.len() > crate::tab::inspector::MAX_INSPECTOR_STORAGE_ROWS
                        || a.session_storage.len() > crate::tab::inspector::MAX_INSPECTOR_STORAGE_ROWS
                        || a.cookie_preview.len() > 1024
                })
                || panel.a11y_rows.len() > crate::tab::inspector::MAX_INSPECTOR_A11Y_ROWS
                || panel
                    .rows
                    .iter()
                    .any(|(depth, _, label)| *depth > 9 || label.len() > 8192))
        {
            return Err(ipc::invalid());
        }
        if let Some(s) = &self.status
            && (!(0.1..=10.0).contains(&s.zoom)
                || s.title.len() > 16384
                || s.matches > u32::MAX as usize
                || s.active_match.is_some_and(|i| i >= s.matches)
                || s.cache_scopes.len() > 64
                || s.cache_scopes
                    .iter()
                    .any(|&scope| !crate::resource_cache::is_ephemeral_scope(scope)))
        {
            return Err(ipc::invalid());
        }
        let has_frame = self.delta.is_some() || self.frame_shm.is_some();
        if self.opened.len() > MAX_INPUT
            || self.popup_ops.len() > MAX_INPUT
            || (self.delta.is_some() && self.frame_shm.is_some())
            || (has_frame && self.status.is_none())
        {
            return Err(ipc::invalid());
        }
        let icon = self.icon.map(|o| {
            o.map(|i| RgbaImage {
                width: i.width,
                height: i.height,
                data: i.data,
            })
        });
        Ok(Output {
            status: self.status,
            frame: None,
            deltas: VecDeque::new(),
            video: None,
            icon,
            pointer: self.pointer,
            context: self.context,
            inspector: self.inspector,
            opened: self
                .opened
                .into_iter()
                .map(|(req, focus)| (document_gen, req, focus))
                .collect(),
            popup_ops: self
                .popup_ops
                .into_iter()
                .map(|(seq, op)| (document_gen, seq, op))
                .collect(),
            ack: self.ack,
        })
    }
}

impl Output {
    pub(super) fn merge(&mut self, mut other: Output) -> (Vec<Frame>, Option<Option<VideoLayer>>) {
        let mut spare_frames = Vec::new();
        let mut spare_video = None;
        if let Some(status) = other.status {
            if self.status.as_ref().is_some_and(|old| {
                old.generation != status.generation || old.renderer_epoch != status.renderer_epoch
            }) {
                if let Some(f) = self.frame.take() {
                    spare_frames.push(f);
                }
                spare_frames.extend(self.deltas.drain(..));
                spare_video = self.video.replace(None);
                self.inspector = None;
                self.pointer = None;
                self.context = None;
                self.icon = None;
            }
            self.status = Some(status);
        }
        if let Some(mut incoming) = other.frame.take() {
            if incoming.partial_only {
                self.deltas.push_back(incoming);
            } else {
                if let Some(prev) = self.frame.take() {
                    if (prev.w, prev.h) == (incoming.w, incoming.h) {
                        incoming.dirty_y0 = incoming.dirty_y0.min(prev.dirty_y0);
                        incoming.dirty_y1 = incoming.dirty_y1.max(prev.dirty_y1);
                    } else {
                        incoming.dirty_y0 = 0;
                        incoming.dirty_y1 = incoming.h;
                    }
                    spare_frames.push(prev);
                }
                spare_frames.extend(self.deltas.drain(..));
                incoming.base_seq = 0;
                incoming.scroll_shift = None;
                self.frame = Some(incoming);
            }
        }
        if !other.deltas.is_empty() {
            self.deltas.append(&mut other.deltas);
        }
        if let Some(mut video) = other.video.take() {
            if let (Some(next), Some(Some(current))) = (&mut video, &mut self.video) {
                next.keep_newest_picture(current);
            }
            let displaced = self.video.replace(video);
            // A navigation above may already have displaced a real SHM layer,
            // leaving Some(None) here. Never drop that lease under the pipe lock.
            if spare_video.is_none() {
                spare_video = displaced;
            }
        }
        if other.icon.is_some() {
            self.icon = other.icon;
        }
        if other.pointer.is_some() {
            self.pointer = other.pointer;
        }
        if other.context.is_some() {
            self.context = other.context;
        }
        if let Some(mut incoming) = other.inspector {
            if !incoming.network_collected
                && let Some(prev) = &mut self.inspector
                && prev.network_collected
            {
                incoming.network = std::mem::take(&mut prev.network);
                incoming.network_collected = true;
            }
            self.inspector = Some(incoming);
        }
        self.opened.extend(
            other
                .opened
                .into_iter()
                .take(MAX_INPUT.saturating_sub(self.opened.len())),
        );
        for (nav_gen, seq, op) in other.popup_ops {
            let _ = ferrum_js::enqueue_tagged_popup_op(
                &mut self.popup_ops,
                nav_gen,
                seq,
                op,
                MAX_INPUT,
            );
        }
        self.ack = other.ack;
        (spare_frames, spare_video)
    }
}
