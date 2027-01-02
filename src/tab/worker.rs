//! Each desktop tab owns its DOM, interpreter, images, font state and frame
//! buffers in one renderer. The window only owns a small presentation
//! state and forwards input. No JS object, Rc, or borrowed pixel span crosses
//! this boundary. Headless embedders can still drive a local Tab directly.
use super::{inspector::Inspector, *};
use crate::ui::DevToolsTab;
use ferrum_js::Interrupt;
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const MAX_INPUT: usize = 1024;
const MAX_PIXELS: usize = 64 * 1024 * 1024;
mod command;
#[cfg(windows)]
pub(super) mod process;
#[cfg(any(windows, test))]
mod surface;
#[cfg(windows)]
mod wire;
pub(super) use command::Command;
#[derive(Clone, Copy, PartialEq)]
struct View {
    w: u32,
    h: u32,
    dark: bool,
    reduced_motion: bool,
    preserve_net_log: bool,
    lang: crate::i18n::Language,
    caret: bool,
    visible: bool,
    focused: bool,
    panel: Option<DevToolsTab>,
    gpu_video: bool,
}

enum Input {
    Task(Command),
    Move(Rect, f32, f32, Modifiers),
    Wheel(Rect, f32, f32, f32, f32, Modifiers),
    Scroll(f32),
    Leave,
}
impl Input {
    fn transient(&self) -> bool {
        matches!(self, Self::Move(..) | Self::Scroll(..) | Self::Wheel(..))
    }

    // A continuous stream of hover updates must not starve a loading page.
    // Discrete input asks the running batch to yield at the next safe point.
    fn requests_yield(&self) -> bool {
        matches!(self, Self::Scroll(..) | Self::Wheel(..) | Self::Task(
            Command::MouseDown(..) | Command::MouseUp(..) | Command::KeyDown(..)
                | Command::KeyUp(..) | Command::Char(..) | Command::ScrollBy(..)
        ))
    }
}

#[cfg(windows)]
struct ShmLease {
    region: Arc<ferrum_platform::shm::ShmBrokerRegion>,
    kind: u8,
    shm_id: u32,
    slot: u8,
    release_pipe: std::sync::Weak<Pipe>,
}
#[cfg(windows)]
impl ShmLease {
    fn new(
        region: Arc<ferrum_platform::shm::ShmBrokerRegion>,
        kind: u8,
        shm_id: u32,
        slot: u8,
        release_pipe: std::sync::Weak<Pipe>,
    ) -> Self {
        Self {
            region,
            kind,
            shm_id,
            slot,
            release_pipe,
        }
    }
}
#[cfg(windows)]
impl Drop for ShmLease {
    fn drop(&mut self) {
        if let Some(pipe) = self.release_pipe.upgrade() {
            pipe.release_shm_slot(self.kind, self.shm_id, self.slot);
        }
    }
}

enum FramePixels {
    Owned(Vec<u32>),
    #[cfg(windows)]
    Shm(ShmLease),
}
impl Default for FramePixels {
    fn default() -> Self {
        Self::Owned(Vec::new())
    }
}

#[derive(Default)]
struct Frame {
    pixels: FramePixels,
    w: u32,
    h: u32,
    seq: u64,
    base_seq: u64,
    partial_only: bool,
    // Device-pixel offset of the committed video hole in an intermediate
    // compositor frame. The decoder keeps delivering the original geometry.
    video_shift_y: i32,
    scroll_shift: Option<ferrum_platform::GpuScrollShift>,
    dirty_spans: Vec<(u32, u32)>,
    dirty_y0: u32,
    dirty_y1: u32,
}
impl Frame {
    pub(super) fn from_owned(w: u32, h: u32, pixels: Vec<u32>, seq: u64) -> Self {
        Self {
            pixels: FramePixels::Owned(pixels),
            w,
            h,
            seq,
            base_seq: 0,
            partial_only: false,
            video_shift_y: 0,
            scroll_shift: None,
            dirty_spans: vec![(0, h)],
            dirty_y0: 0,
            dirty_y1: h,
        }
    }
    pub(super) fn from_owned_dirty(
        w: u32,
        h: u32,
        pixels: Vec<u32>,
        seq: u64,
        dirty_y0: u32,
        dirty_y1: u32,
    ) -> Self {
        let dy0 = dirty_y0.min(h);
        let dy1 = dirty_y1.min(h);
        Self {
            pixels: FramePixels::Owned(pixels),
            w,
            h,
            seq,
            base_seq: 0,
            partial_only: false,
            video_shift_y: 0,
            scroll_shift: None,
            dirty_spans: if dy1 > dy0 { vec![(dy0, dy1)] } else { Vec::new() },
            dirty_y0: dy0,
            dirty_y1: dy1,
        }
    }
    pub(super) fn from_owned_damage(
        w: u32,
        h: u32,
        pixels: Vec<u32>,
        seq: u64,
        base_seq: u64,
        scroll_shift: Option<ferrum_platform::GpuScrollShift>,
        dirty_spans: Vec<(u32, u32)>,
    ) -> Self {
        let (dy0, dy1) = if dirty_spans.is_empty() {
            (0, 0)
        } else {
            (
                dirty_spans.first().unwrap().0.min(h),
                dirty_spans.last().unwrap().1.min(h),
            )
        };
        Self {
            pixels: FramePixels::Owned(pixels),
            w,
            h,
            seq,
            base_seq,
            partial_only: false,
            video_shift_y: 0,
            scroll_shift,
            dirty_spans,
            dirty_y0: dy0,
            dirty_y1: dy1,
        }
    }
    #[cfg(windows)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_shm_damage(
        lease: ShmLease,
        w: u32,
        h: u32,
        seq: u64,
        base_seq: u64,
        partial_only: bool,
        scroll_shift: Option<ferrum_platform::GpuScrollShift>,
        dirty_spans: Vec<(u32, u32)>,
        dirty_y0: u32,
        dirty_y1: u32,
    ) -> Self {
        Self {
            pixels: FramePixels::Shm(lease),
            w,
            h,
            seq,
            base_seq,
            partial_only,
            video_shift_y: 0,
            scroll_shift,
            dirty_spans,
            dirty_y0: dirty_y0.min(h),
            dirty_y1: dirty_y1.min(h),
        }
    }
    pub(super) fn pixels_slice(&self) -> &[u32] {
        match &self.pixels {
            FramePixels::Owned(v) => v.as_slice(),
            #[cfg(windows)]
            FramePixels::Shm(lease) => {
                let count = (self.w as usize).saturating_mul(self.h as usize);
                lease
                    .region
                    .slot_pixels_u32(lease.slot as usize, count)
                    .unwrap_or(&[])
            }
        }
    }
    pub(super) fn pixels_vec_mut(&mut self) -> Option<&mut Vec<u32>> {
        match &mut self.pixels {
            FramePixels::Owned(v) => Some(v),
            #[cfg(windows)]
            FramePixels::Shm(_) => None,
        }
    }
    pub(super) fn into_owned_pixels(self) -> Option<Vec<u32>> {
        match self.pixels {
            FramePixels::Owned(v) => Some(v),
            #[cfg(windows)]
            FramePixels::Shm(_) => None,
        }
    }
    /// Use the last committed page while an asynchronous resize settles.
    /// Anchors pixels 1:1 at the top-left without letterboxing or aspect-ratio
    /// distortion (eliminating black top/bottom bars when toggling DevTools),
    /// and restricts all writes to the new content rect.
    #[cfg(test)]
    fn present(&self, dst: &mut Painter, vp: Rect) -> bool {
        self.present_dirty(dst, vp, None).is_some()
    }
    /// Copies either `[dy0, dy1)` (when `dirty_rows` is `Some` and dimensions match 1:1)
    /// or the full viewport rect into `dst`, returning the modified window row span `(y0, y1)`.
    fn present_dirty(
        &self,
        dst: &mut Painter,
        vp: Rect,
        dirty_rows: Option<(u32, u32)>,
    ) -> Option<(u32, u32)> {
        let (x, y) = (vp.x.round() as usize, vp.y.round() as usize);
        let (w, h) = (vp.width.round() as usize, vp.height.round() as usize);
        let stride = dst.width as usize;
        if self.w == 0
            || self.h == 0
            || w == 0
            || h == 0
            || x.saturating_add(w) > stride
            || y.saturating_add(h) > dst.height as usize
        {
            return None;
        }
        let (old_w, old_h) = (self.w as usize, self.h as usize);
        let src_pixels = self.pixels_slice();
        if src_pixels.len() < old_w.saturating_mul(old_h) {
            return None;
        }
        if (old_w, old_h) == (w, h) {
            let (row0, row1) = match dirty_rows {
                Some((r0, r1)) => ((r0 as usize).min(h), (r1 as usize).min(h)),
                None => (0, h),
            };
            if row1 > row0 {
                let dst_slice = &mut dst.pixels[(y + row0) * stride..(y + row1) * stride];
                let src_start = row0 * w;
                let src_end = row1 * w;
                for (src, row) in src_pixels[src_start..src_end]
                    .chunks_exact(w)
                    .zip(dst_slice.chunks_exact_mut(stride))
                {
                    row[x..x + w].copy_from_slice(src);
                }
            }
            return Some(((y + row0) as u32, (y + row1) as u32));
        }
        let copy_w = old_w.min(w);
        let copy_h = old_h.min(h);
        for (src, row) in src_pixels
            .chunks_exact(old_w)
            .take(copy_h)
            .zip(dst.pixels[y * stride..].chunks_exact_mut(stride))
        {
            row[x..x + copy_w].copy_from_slice(&src[..copy_w]);
            if copy_w < w {
                let edge = src[old_w - 1];
                row[x + copy_w..x + w].fill(edge);
            }
        }
        if copy_h < h {
            let fill_px = src_pixels[(copy_h - 1) * old_w + (old_w - 1)];
            for row in dst.pixels[(y + copy_h) * stride..(y + h) * stride].chunks_exact_mut(stride)
            {
                row[x..x + w].fill(fill_px);
            }
        }
        Some((y as u32, (y + h) as u32))
    }
    /// Applies an incremental scroll-shift + dirty row spans from `self` (`(w, h) == (vp.w, vp.h)`)
    /// directly onto `dst` at `vp`.
    fn apply_incremental(&self, dst: &mut Painter, vp: Rect) -> bool {
        let (x, y) = (vp.x.round() as usize, vp.y.round() as usize);
        let (w, h) = (vp.width.round() as usize, vp.height.round() as usize);
        let stride = dst.width as usize;
        if (self.w as usize, self.h as usize) != (w, h)
            || w == 0
            || h == 0
            || x.saturating_add(w) > stride
            || y.saturating_add(h) > dst.height as usize
        {
            return false;
        }
        let src_pixels = self.pixels_slice();
        if src_pixels.len() < w.saturating_mul(h) {
            return false;
        }
        if let Some(sh) = self.scroll_shift {
            let rx = (sh.rect.x as usize).min(w);
            let ry = (sh.rect.y as usize).min(h);
            let rw = (sh.rect.width as usize).min(w - rx);
            let rh = (sh.rect.height as usize).min(h - ry);
            if rw > 0 && rh > 0 && sh.dy != 0 {
                dst.scroll_rect_y(x + rx, y + ry, rw, rh, sh.dy as isize);
            }
        }
        for &(r0, r1) in &self.dirty_spans {
            let row0 = (r0 as usize).min(h);
            let row1 = (r1 as usize).min(h);
            if row1 > row0 {
                let dst_slice = &mut dst.pixels[(y + row0) * stride..(y + row1) * stride];
                let src_slice = &src_pixels[row0 * w..row1 * w];
                for (src, row) in src_slice
                    .chunks_exact(w)
                    .zip(dst_slice.chunks_exact_mut(stride))
                {
                    row[x..x + w].copy_from_slice(src);
                }
            }
        }
        true
    }
}

pub(crate) struct ViewportDamageResult {
    pub new_seq: Option<u64>,
    pub gpu_shift: Option<ferrum_platform::GpuScrollShift>,
    pub dirty_boxes: Vec<ferrum_platform::PixelBox>,
}

fn coalesce_row_spans(mut spans: Vec<(u32, u32)>, max_h: u32) -> Vec<(u32, u32)> {
    spans.retain(|&(a, b)| b > a && a < max_h);
    for s in &mut spans {
        s.1 = s.1.min(max_h);
    }
    if spans.len() <= 1 {
        return spans;
    }
    spans.sort_unstable_by_key(|s| s.0);
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(spans.len());
    for (y0, y1) in spans {
        if let Some(last) = out.last_mut()
            && y0 <= last.1.saturating_add(4)
        {
            last.1 = last.1.max(y1);
        } else {
            out.push((y0, y1));
        }
    }
    out
}

/// Transforms accumulated viewport-local dirty row spans `prev_spans` through a subsequent
/// incremental scroll shift `cur_sh` (whose `rect` is in window coordinates) and appends
/// `next_spans`:
/// - The portion of each prior span overlapping `[sh_y0, sh_y1)` shifts by `-cur_sh.dy`,
///   clamped to `[sh_y0, sh_y1]` (`dy > 0` moves scrollable pixels UP).
/// - Any stationary pixels outside `cur_sh.rect` (pinned `position: fixed` topbars, footers,
///   left/right sidebars, or area outside an inner scrollport) remain at their unshifted rows
///   so GPU `CopySubresourceRegion` + `UpdateSubresource` never drops fixed-bar damage.
fn shift_dirty_spans_for_scroll(
    prev_spans: &[(u32, u32)],
    next_spans: &[(u32, u32)],
    cur_sh: ferrum_platform::GpuScrollShift,
    vp_x: u32,
    vp_y: u32,
    vp_w: u32,
    vp_h: u32,
) -> Vec<(u32, u32)> {
    let sh_y0 = cur_sh.rect.y.saturating_sub(vp_y).min(vp_h);
    let sh_y1 = sh_y0.saturating_add(cur_sh.rect.height).min(vp_h);
    let full_w = cur_sh.rect.x == vp_x && cur_sh.rect.width == vp_w;
    let mut out = Vec::with_capacity(prev_spans.len() * 2 + next_spans.len());
    for &(r0, r1) in prev_spans {
        if r1 <= r0 {
            continue;
        }
        let ir0 = r0.max(sh_y0);
        let ir1 = r1.min(sh_y1);
        if ir1 > ir0 {
            let nr0 = (ir0 as i32 - cur_sh.dy).clamp(sh_y0 as i32, sh_y1 as i32) as u32;
            let nr1 = (ir1 as i32 - cur_sh.dy).clamp(sh_y0 as i32, sh_y1 as i32) as u32;
            if nr1 > nr0 {
                out.push((nr0, nr1));
            }
        }
        if !full_w {
            out.push((r0, r1));
        } else {
            if r0 < sh_y0 {
                out.push((r0, r1.min(sh_y0)));
            }
            if r1 > sh_y1 {
                out.push((r0.max(sh_y1), r1));
            }
        }
    }
    out.extend_from_slice(next_spans);
    coalesce_row_spans(out, vp_h)
}

#[derive(Clone)]
enum VideoPlanes {
    Owned(ferrum_platform::Nv12Frame),
    #[cfg(windows)]
    Shm {
        lease: Arc<ShmLease>,
        width: u32,
        height: u32,
        stride_y: u32,
        stride_uv: u32,
        y_len: usize,
        uv_offset: usize,
        uv_len: usize,
        bt709: bool,
        full_range: bool,
        serial: u64,
    },
}

#[derive(Clone)]
struct VideoLayer {
    dst_rect: Rect,
    clip_rect: Rect,
    planes: VideoPlanes,
}

/// Renderer player IDs are process-local. The window's D3D texture cache is
/// shared between tabs, so it needs a separate player ID in the high 24 bits.
/// Keep the original serial in the layer for ordering incoming IPC packets.
struct PresentedVideo {
    layer: VideoLayer,
    player: u64,
    last_submission: Option<u64>,
    suspended: bool,
}

impl PresentedVideo {
    fn receive(mut layer: VideoLayer, current: Option<&mut Self>) -> Self {
        let mut last_submission = None;
        let mut suspended = false;
        let player = if let Some(current) = current
            && current.layer.serial() >> 40 == layer.serial() >> 40
        {
            let old_serial = current.layer.serial();
            layer.keep_newest_picture(&mut current.layer);
            // Publication numbers belong to the player, not its decoder or
            // texture size. A genuine gap can straddle an ABR transition.
            last_submission = current.last_submission;
            suspended = current.suspended && layer.serial() == old_serial;
            current.player
        } else {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(0);
            // Reserve 0 and the all-ones texture initialization sentinel.
            NEXT.fetch_add(1, Ordering::Relaxed) % 0x00ff_fffe + 1
        };
        Self { layer, player, last_submission, suspended }
    }

    fn suspend(&mut self) {
        self.last_submission = None;
        self.suspended = true;
    }

    fn display_serial(&self) -> u64 {
        (self.player << 40) | (self.layer.serial() & ((1 << 40) - 1))
    }

    /// Discard repeated UI presents of the same texture. Never bridge a
    /// hidden interval, a CPU fallback or a switch to another source.
    fn submitted(&mut self, serial: Option<u64>) -> Option<(u64, u64)> {
        if serial != Some(self.display_serial()) {
            self.suspend();
            return None;
        }
        if self.suspended {
            return None;
        }
        let current = self.layer.serial();
        let previous = self.last_submission.replace(current)?;
        (current > previous.saturating_add(1)).then_some((previous, current))
    }

    fn as_gpu_overlay(&self, vp: Rect, shift_y: i32) -> Option<ferrum_platform::GpuVideoOverlay<'_>> {
        let mut overlay = self.layer.as_gpu_overlay(vp, shift_y)?;
        overlay.serial = self.display_serial();
        Some(overlay)
    }
}

impl VideoLayer {
    fn serial(&self) -> u64 {
        match &self.planes {
            VideoPlanes::Owned(frame) => frame.serial,
            #[cfg(windows)]
            VideoPlanes::Shm { serial, .. } => *serial,
        }
    }

    /// A slow page paint can finish after several direct video packets. Take
    /// the page's new geometry, but never rewind the same player's pictures.
    /// A seek publishes a new serial even when the media timestamp goes back.
    fn keep_newest_picture(&mut self, previous: &mut Self) {
        let (incoming, shown) = (self.serial(), previous.serial());
        if incoming >> 40 == shown >> 40 && incoming < shown {
            // The caller releases displaced SHM leases outside the pipe lock.
            std::mem::swap(&mut self.planes, &mut previous.planes);
        }
    }

    /// Translates viewport-local video coordinates into window coordinates and
    /// strictly intersects `clip_rect` with `vp` so a renderer can never paint
    /// video pixels over trusted browser chrome.
    fn as_gpu_overlay(&self, vp: Rect, shift_y: i32) -> Option<ferrum_platform::GpuVideoOverlay<'_>> {
        let top = vp.y + self.clip_rect.y + shift_y as f32;
        let clip_x0 = (vp.x + self.clip_rect.x).max(vp.x);
        let clip_y0 = top.max(vp.y);
        let clip_x1 = (vp.x + self.clip_rect.x + self.clip_rect.width).min(vp.x + vp.width);
        let clip_y1 = (top + self.clip_rect.height).min(vp.y + vp.height);
        if clip_x1 <= clip_x0 + 0.5 || clip_y1 <= clip_y0 + 0.5 {
            return None;
        }
        let dst_rect = ferrum_platform::VideoRect {
            x: vp.x + self.dst_rect.x,
            y: vp.y + self.dst_rect.y + shift_y as f32,
            width: self.dst_rect.width,
            height: self.dst_rect.height,
        };
        let clip_rect = ferrum_platform::VideoRect {
            x: clip_x0,
            y: clip_y0,
            width: clip_x1 - clip_x0,
            height: clip_y1 - clip_y0,
        };
        match &self.planes {
            VideoPlanes::Owned(nv12) => Some(ferrum_platform::GpuVideoOverlay {
                dst_rect,
                clip_rect,
                src_w: nv12.width,
                src_h: nv12.height,
                stride_y: nv12.stride_y,
                stride_uv: nv12.stride_uv,
                bt709: nv12.bt709,
                full_range: nv12.full_range,
                serial: nv12.serial,
                y_plane: nv12.y_plane()?,
                uv_plane: nv12.uv_plane()?,
            }),
            #[cfg(windows)]
            VideoPlanes::Shm {
                lease,
                width,
                height,
                stride_y,
                stride_uv,
                y_len,
                uv_offset,
                uv_len,
                bt709,
                full_range,
                serial,
            } => {
                let slot = lease.slot as usize;
                let y_plane = lease.region.slot_slice(slot, 0, *y_len)?;
                let uv_plane = lease.region.slot_slice(slot, *uv_offset, *uv_len)?;
                Some(ferrum_platform::GpuVideoOverlay {
                    dst_rect,
                    clip_rect,
                    src_w: *width,
                    src_h: *height,
                    stride_y: *stride_y,
                    stride_uv: *stride_uv,
                    bt709: *bt709,
                    full_range: *full_range,
                    serial: *serial,
                    y_plane,
                    uv_plane,
                })
            }
        }
    }
}

#[derive(Clone)]
struct Status {
    title: String,
    preferences_request: u64,
    url: Url,
    base: Url,
    tls: Option<String>,
    version: Option<ferrum_net::HttpVersion>,
    from_cache: bool,
    has_csp: bool,
    generation: u64,
    back: bool,
    forward: bool,
    back_same_doc: bool,
    forward_same_doc: bool,
    loading: bool,
    busy: bool,
    /// When `busy` is driven solely by animated image frames (no 60 Hz JS/CSS work),
    /// carries the exact remaining milliseconds until the next image frame transition.
    image_anim_delay_ms: Option<u32>,
    height: Option<f32>,
    scroll: (f32, f32),
    zoom: f32,
    focused: Option<usize>,
    top_layer: Option<usize>,
    link: Option<String>,
    selected: bool,
    pointer_captured: bool,
    matches: usize,
    active_match: Option<usize>,
    pending_doc_net: u16,
    pending_bg_net: u16,
    cum_js_us: u64,
    cum_style_us: u64,
    cum_layout_us: u64,
    cum_paint_us: u64,
    scroll_blit_hit: bool,
    dirty_pixels_pct: u8,
    telemetry_seq: u32,
    renderer_epoch: u32,
    window_name: Option<String>,
    /// Ephemeral processed-cache scopes owned by this renderer's descendant
    /// frame tree (sandboxed iframes live in the renderer's own `Tab`, not
    /// in the UI shell). The shell releases them with the tab.
    cache_scopes: Vec<u64>,
}
impl Status {
    fn new(tab: &Tab) -> Self {
        let (pending_doc_net, pending_bg_net) = tab.active_network_counts();
        let (
            cum_js_us,
            cum_style_us,
            cum_layout_us,
            cum_paint_us,
            scroll_blit_hit,
            dirty_pixels_pct,
            telemetry_seq,
        ) = tab.tree_stage_timings();
        Self {
            title: tab.title.chars().take(4096).collect(),
            preferences_request: tab.preferences_request,
            url: tab.url.clone(),
            base: tab.resolve_base_url.clone(),
            tls: tab.tls_info.clone(),
            version: tab.http_version,
            from_cache: tab.loaded_from_cache,
            has_csp: tab.csp.is_some(),
            generation: tab.nav_generation,
            back: tab.can_go_back(),
            forward: tab.can_go_forward(),
            back_same_doc: tab.back_is_same_document(),
            forward_same_doc: tab.forward_is_same_document(),
            loading: tab.is_loading(),
            busy: tab.has_active_work(),
            image_anim_delay_ms: image_anim_delay_ms(tab, Instant::now()),
            height: tab.page_height(),
            scroll: (tab.scroll_x, tab.scroll_y),
            zoom: tab.zoom,
            focused: tab.interaction.focused.map(|n| n.0),
            top_layer: tab.fullscreen_element().map(|n| n.0),
            link: tab.hovered_link.clone(),
            selected: !tab.selected_text_str().is_empty(),
            pointer_captured: tab.is_capturing_pointer(),
            matches: tab.search_matches.len(),
            active_match: tab.active_match,
            pending_doc_net,
            pending_bg_net,
            cum_js_us,
            cum_style_us,
            cum_layout_us,
            cum_paint_us,
            scroll_blit_hit,
            dirty_pixels_pct,
            telemetry_seq,
            renderer_epoch: ferrum_js::current_net_request_epoch(),
            window_name: tab.current_window_name().and_then(|n| {
                let mut end = n.len().min(4096);
                while end > 0 && !n.is_char_boundary(end) {
                    end -= 1;
                }
                (end > 0).then(|| n[..end].to_owned())
            }),
            cache_scopes: tab.ephemeral_cache_scopes(),
        }
    }
}
struct Cursor {
    x: f32,
    y: f32,
    icon: CursorIcon,
    hit: Option<HitResult>,
}
struct Work {
    view: View,
    input: VecDeque<Input>,
    // (document generation, previous and next submitted renderer serials).
    video_gaps: Vec<(u64, u64, u64)>,
    version: u64,
    serial: u64,
    force_full_paint: bool,
}
#[derive(Default)]
struct Output {
    status: Option<Status>,
    frame: Option<Frame>,
    deltas: VecDeque<Frame>,
    video: Option<Option<VideoLayer>>,
    icon: Option<Option<RgbaImage>>,
    pointer: Option<Cursor>,
    context: Option<ContextReply>,
    inspector: Option<Inspector>,
    opened: VecDeque<(u64, ferrum_js::OpenTabRequest, bool)>,
    popup_ops: VecDeque<(u64, u64, ferrum_js::PopupOp)>,
    ack: u64,
}
struct State {
    tick: bool,
    // A due service turn following a wheel commit may not acknowledge
    // input which arrived while the committed frame was being published.
    after_wheel: Option<(View, u64, u64)>,
    force_full_paint: bool,
    closed: bool,
    failed: bool,
    #[cfg(windows)]
    process: Option<std::sync::Weak<ferrum_platform::sandbox::Process>>,
    #[cfg(windows)]
    broker_inflight: Option<Arc<std::sync::atomic::AtomicU16>>,
    #[cfg(windows)]
    next_document: Option<process::Navigation>,
    #[cfg(windows)]
    starting: Option<Instant>,
    #[cfg(windows)]
    shm_releases: Vec<(u8, u32, u8)>,
    #[cfg(windows)]
    request_video_shm_bytes: u32,
    view: View,
    serial: u64,
    input: VecDeque<Input>,
    video_gaps: Vec<(u64, u64, u64)>,
    spare: Vec<u32>,
    spare_meta: (u64, u32, u32),
    output: Output,
}
impl State {
    fn enqueue(&mut self, input: Input) {
        if let Some(last) = self.input.back_mut() {
            match (last, &input) {
                (Input::Move(..), Input::Move(..)) | (Input::Scroll(..), Input::Scroll(..)) => {
                    self.input.pop_back();
                }
                // At a limit, clamping two opposite steps separately can
                // produce movement even when their sum would be zero.
                (Input::Wheel(vp, x, y, dx, dy, mods), Input::Wheel(next, nx, ny, ndx, ndy, nmods))
                    if *vp == *next && *x == *nx && *y == *ny && *mods == *nmods
                        && dx.signum() == ndx.signum() && dy.signum() == ndy.signum()
                        && (*dx == 0.) == (*ndx == 0.) && (*dy == 0.) == (*ndy == 0.) =>
                {
                    *dx += ndx;
                    *dy += ndy;
                    return;
                }
                _ => {}
            }
        }
        if self.input.len() >= MAX_INPUT {
            if let Some(i) = self.input.iter().position(Input::transient) {
                self.input.remove(i);
            } else {
                return;
            }
        }
        self.input.push_back(input);
    }
}
struct Pipe {
    state: Mutex<State>,
    wake: Condvar,
    interrupt: Interrupt,
    // The compositor may preview retained wheel input even though its
    // previous yield request has been consumed by a service turn.
    retained_wheel: std::sync::atomic::AtomicBool,
    ui_wake: Arc<OnceLock<ferrum_platform::WindowWaker>>,
}
impl Pipe {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    #[cfg(any(windows, test))]
    fn motion_input_pending(&self) -> bool {
        self.interrupt.is_yield_requested()
            || self.retained_wheel.load(std::sync::atomic::Ordering::Acquire)
    }
    fn new(view: View) -> Arc<Self> {
        Self::with_waker(view, Arc::default())
    }
    fn with_waker(view: View, ui_wake: Arc<OnceLock<ferrum_platform::WindowWaker>>) -> Arc<Self> {
        Arc::new(Self {
            interrupt: Interrupt::default(),
            retained_wheel: std::sync::atomic::AtomicBool::new(false),
            wake: Condvar::new(),
            ui_wake,
            state: Mutex::new(State {
                tick: false,
                after_wheel: None,
                force_full_paint: false,
                closed: false,
                failed: false,
                #[cfg(windows)]
                process: None,
                #[cfg(windows)]
                broker_inflight: None,
                #[cfg(windows)]
                next_document: None,
                #[cfg(windows)]
                starting: None,
                #[cfg(windows)]
                shm_releases: Vec::new(),
                #[cfg(windows)]
                request_video_shm_bytes: 0,
                serial: 0,
                view,
                input: VecDeque::new(),
                video_gaps: Vec::new(),
                spare: Vec::new(),
                spare_meta: (0, 0, 0),
                output: Output::default(),
            }),
        })
    }
    #[inline]
    fn wake_ui(&self) {
        if let Some(waker) = self.ui_wake.get() {
            waker.wake();
        }
    }
    fn work(&self) -> Option<Work> {
        let mut state = self.lock();
        while !state.closed && !state.tick && state.input.is_empty() {
            state = self.wake.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        if state.closed {
            return None;
        }
        #[cfg(windows)]
        if state.next_document.is_some() {
            return None;
        }
        // An overlapping stream of wheel packets must not push the service
        // turn behind yet another input-only frame. Leave those packets
        // and the newer serial available to the pump.
        // Discrete input, a different document or a new viewport win.
        if let Some((view, version, serial)) = state.after_wheel.take()
            && view == state.view && version == self.interrupt.version()
            && !state.force_full_paint && !state.input.is_empty()
            && state.input.iter().all(|e| matches!(e, Input::Wheel(..) | Input::Move(..)))
        {
            // The queue lock serializes this clear with incoming events.
            // A new request still interrupts JS at the next safe point.
            self.retained_wheel.store(
                state.input.iter().any(|e| matches!(e, Input::Wheel(..))),
                std::sync::atomic::Ordering::Release,
            );
            self.interrupt.clear_yield();
            return Some(Work {
                view, version, serial,
                input: VecDeque::new(),
                video_gaps: Vec::new(),
                force_full_paint: false,
            });
        }
        state.tick = false;
        let force_full_paint = std::mem::take(&mut state.force_full_paint);
        let input = std::mem::take(&mut state.input);
        self.retained_wheel.store(false, std::sync::atomic::Ordering::Release);
        self.interrupt.clear_yield();
        Some(Work {
            view: state.view,
            input,
            video_gaps: std::mem::take(&mut state.video_gaps),
            version: self.interrupt.version(),
            serial: state.serial,
            force_full_paint,
        })
    }
    #[cfg(windows)]
    fn release_shm_slot(&self, kind: u8, shm_id: u32, slot: u8) {
        let mut state = self.lock();
        if !state.closed && state.shm_releases.len() < 256 {
            state.shm_releases.push((kind, shm_id, slot));
            self.wake.notify_one();
        }
    }
    #[cfg(windows)]
    fn request_video_shm(&self, needed_bytes: u32) {
        let mut state = self.lock();
        if !state.closed && needed_bytes > state.request_video_shm_bytes {
            state.request_video_shm_bytes = needed_bytes;
            self.wake.notify_one();
        }
    }
    #[cfg(windows)]
    fn next_supervisor_event(&self) -> Option<SupervisorEvent> {
        let mut state = self.lock();
        while !state.closed
            && state.next_document.is_none()
            && !state.tick
            && !state.force_full_paint
            && state.input.is_empty()
            && state.shm_releases.is_empty()
            && state.request_video_shm_bytes == 0
        {
            state = self.wake.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        if state.closed || state.next_document.is_some() {
            return None;
        }
        let shm_releases = std::mem::take(&mut state.shm_releases);
        let request_video_shm_bytes = std::mem::take(&mut state.request_video_shm_bytes);
        let work = if state.tick || state.force_full_paint || !state.input.is_empty() {
            state.tick = false;
            Some(Work {
                view: state.view,
                input: std::mem::take(&mut state.input),
                video_gaps: std::mem::take(&mut state.video_gaps),
                version: self.interrupt.version(),
                serial: state.serial,
                force_full_paint: std::mem::take(&mut state.force_full_paint),
            })
        } else {
            None
        };
        Some(SupervisorEvent {
            work,
            shm_releases,
            request_video_shm_bytes,
        })
    }
    fn stop(&self) {
        let mut state = self.lock();
        if !state.closed {
            state.closed = true;
            #[cfg(windows)]
            if let Some(process) = state.process.take().and_then(|p| p.upgrade()) {
                process.stop();
            }
            self.interrupt.cancel();
            self.wake.notify_one();
        }
    }
}

#[cfg(windows)]
struct SupervisorEvent {
    work: Option<Work>,
    shm_releases: Vec<(u8, u32, u8)>,
    request_video_shm_bytes: u32,
}

pub(super) struct Client {
    pipe: Arc<Pipe>,
    thread: Option<JoinHandle<()>>,
    retry_width: std::cell::Cell<f32>,
    frame: Option<Frame>,
    pending_deltas: VecDeque<Frame>,
    committed_seq: Option<u64>,
    video: Option<PresentedVideo>,
    video_shift_y: i32,
    video_dirty: bool,
    pending_dirty_rows: Option<(u32, u32)>,
    pointer: Option<Cursor>,
    pub(super) inspector: Inspector,
    pub(super) height: Option<f32>,
    pub(super) top_layer: Option<NodeId>,
    pub(super) matches: usize,
    pub(super) back: bool,
    pub(super) forward: bool,
    pub(super) back_same_doc: bool,
    pub(super) forward_same_doc: bool,
    pub(super) committed_url: Option<Url>,
    pub(super) has_csp: bool,
    pub(super) selected: bool,
    pub(super) pointer_captured: bool,
    busy: std::cell::Cell<bool>,
    image_anim_deadline: std::cell::Cell<Option<(Instant, bool)>>,
    suppress_fullscreen: u64,
    suppress_console: u64,
    pending_scroll_serial: std::cell::Cell<u64>,
    suppress_network: u64,
    suppress_perf: u64,
    preserve_net_log: bool,
    saved_preserved_network: Vec<NetLogEntry>,
    provisional_nav_entry: Option<NetLogEntry>,
    inspector_received_at: Option<Instant>,
    pending_doc_net: u16,
    pending_bg_net: u16,
    last_stage_timings: (u64, u64, u64, u64, bool, u8, u32, u32),
    work_dispatched_at: std::cell::Cell<Option<Instant>>,
    last_ram_poll: Option<Instant>,
    cached_ram_bytes: (u64, u64),
    ack: u64,
    last_tick: std::cell::Cell<Instant>,
    opened: VecDeque<(u64, ferrum_js::OpenTabRequest, bool)>,
    popup_ops: VecDeque<(u64, u64, ferrum_js::PopupOp)>,
}
impl Drop for Client {
    fn drop(&mut self) {
        self.pipe.stop();
    }
}

const BROKER_PROVISIONAL_ID_BIT: u64 = 1u64 << 63;

impl Client {
    pub(super) fn net_snapshot_elapsed_ms(&self, now: Instant) -> u64 {
        self.inspector_received_at
            .map_or(0, |t| now.saturating_duration_since(t).as_millis() as u64)
    }

    fn clear_provisional_nav_entry(&mut self) {
        if let Some(prov) = self.provisional_nav_entry.take() {
            self.inspector.network.retain(|e| e.id != prov.id);
        }
    }

    fn fold_into_preserved_network(&mut self, entries: Vec<NetLogEntry>, cancel_active: bool, elapsed_ms: u64) {
        for mut entry in entries {
            if cancel_active && entry.state.is_active() {
                entry.state = NetReqState::Canceled;
                entry.duration_ms = entry.duration_ms.saturating_add(elapsed_ms);
            }
            if entry.id != 0
                && let Some(existing) = self
                    .saved_preserved_network
                    .iter_mut()
                    .find(|m| m.id == entry.id)
            {
                *existing = entry;
            } else {
                self.saved_preserved_network.push(entry);
            }
        }
        let max_kept = crate::tab::inspector::MAX_INSPECTOR_NET_ROWS.saturating_sub(1);
        Inspector::trim_network_entries(&mut self.saved_preserved_network, max_kept);
    }

    fn send(&self, input: Input) {
        let mut state = self.pipe.lock();
        if state.closed {
            return;
        }
        let is_scroll_pos = matches!(input, Input::Scroll(..));
        let urgent_input = input.requests_yield();
        state.enqueue(input);
        state.serial = state.serial.wrapping_add(1);
        if is_scroll_pos {
            self.pending_scroll_serial.set(state.serial);
        }
        if self.work_dispatched_at.get().is_none() {
            self.work_dispatched_at.set(Some(Instant::now()));
        }
        if urgent_input {
            let now = Instant::now();
            self.pipe.interrupt.request_yield();
            self.busy.set(true);
            self.image_anim_deadline.set(None);
            self.last_tick
                .set(now.checked_sub(Duration::from_secs(1)).unwrap_or(now));
            state.tick = true;
        }
        self.pipe.wake.notify_one();
    }
    pub(super) fn post(&self, command: Command) {
        self.send(Input::Task(command));
    }
    pub(super) fn navigate(&mut self, command: Command) {
        let nav_preview = match &command {
            Command::Navigate(req, _, _) => Some((req.method.clone(), req.url.to_string())),
            _ => None,
        };
        let preserve = self.preserve_net_log;
        let old_output = {
            let mut state = self.pipe.lock();
            self.pipe.interrupt.cancel();
            state.view.preserve_net_log = preserve;
            state.input.clear();
            state.video_gaps.clear();
            state.input.push_back(Input::Task(command));
            state.serial = state.serial.wrapping_add(1);
            let old_out = std::mem::take(&mut state.output);
            self.pipe.wake.notify_one();
            old_out
        };
        drop(old_output);
        let now_inst = Instant::now();
        let now_ms = net_now_ms();
        let elapsed_ms = self.net_snapshot_elapsed_ms(now_inst);
        if preserve {
            let prev_rows = std::mem::take(&mut self.inspector.network);
            self.fold_into_preserved_network(prev_rows, true, elapsed_ms);
            self.provisional_nav_entry = None;
        } else {
            self.saved_preserved_network.clear();
            self.provisional_nav_entry = None;
            self.inspector.network.clear();
        }
        self.provisional_nav_entry = nav_preview.map(|(method, url)| NetLogEntry {
            id: BROKER_PROVISIONAL_ID_BIT | ferrum_js::next_net_request_id(),
            state: NetReqState::Pending,
            kind: NetInitiatorKind::Document,
            method,
            url,
            status: 0,
            from_cache: false,
            content_type: String::new(),
            size_bytes: 0,
            encoded_body_size: 0,
            transfer_size: 0,
            started_ms: now_ms,
            duration_ms: 0,
            is_subframe: false,
        });
        self.inspector.network = self.saved_preserved_network.clone();
        if let Some(prov) = &self.provisional_nav_entry {
            self.inspector.network.push(prov.clone());
        }
        self.inspector.network_collected = true;
        self.inspector_received_at = Some(now_inst);
        self.committed_url = None;
        self.back_same_doc = false;
        self.forward_same_doc = false;
        self.top_layer = None;
        self.pointer = None;
        self.video = None;
        self.video_dirty = false;
        self.pending_deltas.clear();
        self.committed_seq = None;
        self.pending_dirty_rows = None;
        self.suppress_console = 0;
        self.suppress_network = 0;
        self.suppress_perf = 0;
        self.pending_doc_net = 1;
        self.pending_bg_net = 0;
        self.work_dispatched_at.set(Some(Instant::now()));
        self.pending_scroll_serial.set(0);
        self.busy.set(true);
        self.image_anim_deadline.set(None);
    }
    pub(super) fn clear_console(&mut self) {
        self.inspector.console.clear();
        let mut state = self.pipe.lock();
        if state.closed {
            return;
        }
        state.enqueue(Input::Task(Command::ClearConsole));
        state.serial = state.serial.wrapping_add(1);
        self.suppress_console = state.serial;
        if self.work_dispatched_at.get().is_none() {
            self.work_dispatched_at.set(Some(Instant::now()));
        }
        self.pipe.wake.notify_one();
    }
    pub(super) fn clear_net_log(&mut self) {
        self.saved_preserved_network.clear();
        self.provisional_nav_entry = None;
        self.inspector.network.retain(|e| e.state.is_active());
        let mut state = self.pipe.lock();
        if state.closed {
            return;
        }
        state.enqueue(Input::Task(Command::ClearNetLog));
        state.serial = state.serial.wrapping_add(1);
        self.suppress_network = state.serial;
        if self.work_dispatched_at.get().is_none() {
            self.work_dispatched_at.set(Some(Instant::now()));
        }
        self.pipe.wake.notify_one();
    }
    pub(super) fn set_preserve_net_log(&mut self, preserve: bool) {
        self.preserve_net_log = preserve;
        if !preserve {
            self.saved_preserved_network.clear();
        }
        self.configure(|v| v.preserve_net_log = preserve);
    }
    pub(super) fn set_audio_muted(&mut self, muted: bool) {
        let mut state = self.pipe.lock();
        if state.closed {
            return;
        }
        state.enqueue(Input::Task(Command::SetAudioMuted(muted)));
        drop(state);
        self.pipe.wake.notify_one();
    }
    pub(super) fn clear_perf_log(&mut self) {
        if let Some(perf) = &mut self.inspector.perf {
            perf.long_tasks.clear();
            perf.scroll_blit_hit_pct = 0;
            perf.style_recalcs = 0;
            perf.layout_passes = 0;
            perf.paint_passes = 0;
        }
        let mut state = self.pipe.lock();
        if state.closed {
            return;
        }
        state.enqueue(Input::Task(Command::ClearPerfLog));
        state.serial = state.serial.wrapping_add(1);
        self.suppress_perf = state.serial;
        if self.work_dispatched_at.get().is_none() {
            self.work_dispatched_at.set(Some(Instant::now()));
        }
        self.pipe.wake.notify_one();
    }
    pub(super) fn debug_toggle_breakpoint(&mut self, url: String, line: u32) {
        let mut state = self.pipe.lock();
        if state.closed {
            return;
        }
        state.enqueue(Input::Task(Command::DebugToggleBreakpoint(url, line)));
        state.serial = state.serial.wrapping_add(1);
        if self.work_dispatched_at.get().is_none() {
            self.work_dispatched_at.set(Some(Instant::now()));
        }
        self.pipe.wake.notify_one();
    }
    pub(super) fn debug_command(&mut self, cmd: u8) {
        let mut state = self.pipe.lock();
        if state.closed {
            return;
        }
        state.enqueue(Input::Task(Command::DebugCommand(cmd)));
        state.serial = state.serial.wrapping_add(1);
        if self.work_dispatched_at.get().is_none() {
            self.work_dispatched_at.set(Some(Instant::now()));
        }
        self.pipe.wake.notify_one();
    }
    pub(super) fn stop(&mut self) {
        let old_output = {
            let mut state = self.pipe.lock();
            self.pipe.interrupt.cancel();
            let mut had_clear_console = false;
            let mut had_clear_net = false;
            let mut pending_nav: Option<Input> = None;
            for item in state.input.drain(..) {
                match item {
                    Input::Task(Command::ClearConsole) => had_clear_console = true,
                    Input::Task(Command::ClearNetLog) => had_clear_net = true,
                    nav @ Input::Task(Command::Navigate(..)) => pending_nav = Some(nav),
                    _ => {}
                }
            }
            state.video_gaps.clear();
            if let Some(nav) = pending_nav {
                state.input.push_back(nav);
            }
            if had_clear_console {
                state.input.push_back(Input::Task(Command::ClearConsole));
            }
            if had_clear_net {
                state.input.push_back(Input::Task(Command::ClearNetLog));
            }
            state.input.push_back(Input::Task(Command::Stop));
            state.serial = state.serial.wrapping_add(1);
            if had_clear_console {
                self.suppress_console = state.serial;
            }
            if had_clear_net {
                self.suppress_network = state.serial;
            }
            let old_out = std::mem::take(&mut state.output);
            self.pipe.wake.notify_one();
            old_out
        };
        drop(old_output);
        let now_inst = Instant::now();
        let elapsed_ms = self.net_snapshot_elapsed_ms(now_inst);
        self.provisional_nav_entry = None;
        for entry in &mut self.inspector.network {
            if entry.state.is_active() {
                entry.state = NetReqState::Canceled;
                entry.duration_ms = entry.duration_ms.saturating_add(elapsed_ms);
            }
        }
        self.inspector_received_at = Some(now_inst);
        self.pending_doc_net = 0;
        self.pending_bg_net = 0;
        self.work_dispatched_at.set(Some(now_inst));
        self.busy.set(true);
        self.image_anim_deadline.set(None);
    }
    fn leave(&mut self) {
        let mut state = self.pipe.lock();
        self.top_layer = None;
        if state.closed
            || (self.ack < self.suppress_fullscreen && state.serial == self.suppress_fullscreen)
        {
            return;
        }
        state.input.push_back(Input::Leave);
        state.serial = state.serial.wrapping_add(1);
        self.suppress_fullscreen = state.serial;
        self.pipe.wake.notify_one();
    }
    fn configure(&self, f: impl FnOnce(&mut View)) {
        let mut state = self.pipe.lock();
        let old = state.view;
        f(&mut state.view);
        if state.view != old {
            if (old.w, old.h) != (state.view.w, state.view.h) {
                self.pipe.interrupt.request_yield();
            }
            state.serial = state.serial.wrapping_add(1);
            state.tick = true;
            if self.work_dispatched_at.get().is_none() {
                self.work_dispatched_at.set(Some(Instant::now()));
            }
            self.pipe.wake.notify_one();
        }
    }

    pub(super) fn active_network_counts(&self, shell_loading: bool) -> (u16, u16) {
        let mut doc = self.pending_doc_net;
        let bg = self.pending_bg_net;
        if doc == 0 && shell_loading {
            doc = 1;
        }
        #[cfg(windows)]
        if doc == 0 && bg == 0 {
            let broker = self
                .pipe
                .lock()
                .broker_inflight
                .as_ref()
                .map_or(0, |a| a.load(std::sync::atomic::Ordering::Relaxed));
            if broker > 0 {
                if self.committed_url.is_none() {
                    doc = broker;
                } else {
                    return (0, broker);
                }
            }
        }
        (doc, bg)
    }

    pub(super) fn poll_process_memory(&mut self) -> (u64, u64) {
        let now = Instant::now();
        if self
            .last_ram_poll
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(500))
        {
            self.last_ram_poll = Some(now);
            let mut queried = None;
            #[cfg(windows)]
            {
                let proc_arc = self
                    .pipe
                    .lock()
                    .process
                    .as_ref()
                    .and_then(std::sync::Weak::upgrade);
                if let Some(p) = proc_arc {
                    queried = p.memory_bytes();
                }
            }
            if let Some(mem) = queried.or_else(ferrum_platform::current_process_memory_bytes) {
                self.cached_ram_bytes = mem;
            }
        }
        self.cached_ram_bytes
    }

    pub(super) fn cached_process_memory(&self) -> (u64, u64) {
        self.cached_ram_bytes
    }

    pub(super) fn live_stall_ms(&self, now: Instant) -> u32 {
        let Some(since) = self.work_dispatched_at.get() else {
            return 0;
        };
        let state = self.pipe.lock();
        if state.closed || self.ack.max(state.output.ack) >= state.serial {
            return 0;
        }
        now.saturating_duration_since(since)
            .as_millis()
            .min(u32::MAX as u128) as u32
    }

    pub(super) fn latest_stage_timings(&self) -> (u64, u64, u64, u64, bool, u8, u32, u32) {
        self.last_stage_timings
    }
    pub(super) fn viewport(&self, w: f32, h: f32, dark: bool) {
        self.configure(|v| {
            v.w = w.round().max(1.) as u32;
            v.h = h.round().max(1.) as u32;
            v.dark = dark;
        });
    }
    fn retry_button(view: Rect, width: f32) -> Rect {
        Rect {
            x: view.x + ((view.width - 430.) * 0.5).max(20.),
            y: view.y + view.height * 0.5 + 14.,
            width,
            height: 40.,
        }
    }
    pub(super) fn retry_hit(&self, view: Rect, x: f32, y: f32) -> bool {
        self.thread.is_none() && Self::retry_button(view, self.retry_width.get()).contains(x, y)
    }
    pub(super) fn paint(
        &self,
        dst: &mut Painter,
        fonts: &mut FontSystem,
        vp: Rect,
        caret: bool,
        dark: bool,
        reduced_motion: bool,
        lang: crate::i18n::Language,
    ) {
        let _ = self.paint_dirty(dst, fonts, vp, caret, dark, reduced_motion, lang, None);
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_dirty(
        &self,
        dst: &mut Painter,
        fonts: &mut FontSystem,
        vp: Rect,
        caret: bool,
        dark: bool,
        reduced_motion: bool,
        lang: crate::i18n::Language,
        dirty_rows: Option<(u32, u32)>,
    ) -> (u32, u32) {
        let full_span = (
            vp.y.round().max(0.0) as u32,
            (vp.y + vp.height).round().max(0.0) as u32,
        );
        if self.thread.is_none() {
            let s = lang.strings();
            let palette = crate::ui::UiPalette::for_theme(dark);
            let btn_label = s.crashed_reload_label();
            let text_w = fonts.measure_text(&btn_label, crate::assets::FONT_UI, 15., 600, false, 0.);
            let width = (text_w + 36.).max(171.).min((vp.width - 40.).max(171.));
            self.retry_width.set(width);
            let b = Self::retry_button(vp, width);
            dst.push_clip(vp.x, vp.y, vp.width, vp.height);
            dst.fill_rect(vp.x, vp.y, vp.width, vp.height, palette.toolbar_bg);
            dst.draw_text(
                fonts,
                b.x,
                b.y - 55.,
                s.tab_crashed_heading,
                crate::assets::FONT_HEADING,
                26.,
                700,
                false,
                0.,
                palette.text,
            );
            dst.draw_text(
                fonts,
                b.x,
                b.y - 23.,
                s.tab_crashed_desc,
                crate::assets::FONT_UI,
                16.,
                400,
                false,
                0.,
                palette.muted,
            );
            dst.fill_rounded_rect(b.x, b.y, b.width, b.height, [9.; 4], palette.primary);
            dst.draw_text(
                fonts,
                b.x + (b.width - text_w) * 0.5,
                b.y + 25.,
                &btn_label,
                crate::assets::FONT_UI,
                15.,
                600,
                false,
                0.,
                palette.on_primary,
            );
            dst.pop_clip();
            return full_span;
        }
        self.configure(|view| {
            view.w = vp.width.round().max(1.) as u32;
            view.h = vp.height.round().max(1.) as u32;
            view.caret = caret;
            view.dark = dark;
            view.reduced_motion = reduced_motion;
            view.lang = lang;
        });
        if let Some(span) = self
            .frame
            .as_ref()
            .and_then(|frame| frame.present_dirty(dst, vp, dirty_rows))
        {
            span
        } else {
            dst.fill_rect(
                vp.x,
                vp.y,
                vp.width,
                vp.height,
                if dark { [16, 17, 20, 255] } else { [241, 242, 245, 255] },
            );
            full_span
        }
    }
    fn request_full_repaint(&self) {
        let mut state = self.pipe.lock();
        if !state.closed {
            state.force_full_paint = true;
            state.tick = true;
            self.pipe.wake.notify_one();
        }
    }
    fn recycle_frame(&self, frame: Frame) {
        let (seq, w, h) = (frame.seq, frame.w, frame.h);
        if let Some(pixels) = frame.into_owned_pixels() {
            let mut state = self.pipe.lock();
            state.spare_meta = (seq, w, h);
            state.spare = pixels;
        }
    }
    pub(super) fn preserve_presented_viewport(
        &mut self,
        painter: &Painter,
        vp_px: (u32, u32, u32, u32),
        seq: u64,
    ) {
        if self
            .frame
            .as_ref()
            .is_some_and(|f| !f.partial_only && f.seq >= seq && (f.w, f.h) == (vp_px.2, vp_px.3))
        {
            self.committed_seq = Some(seq);
            return;
        }
        let (vx, vy, vw, vh) = (
            vp_px.0 as usize,
            vp_px.1 as usize,
            vp_px.2 as usize,
            vp_px.3 as usize,
        );
        let stride = painter.width as usize;
        if vw == 0
            || vh == 0
            || vx.saturating_add(vw) > stride
            || vy.saturating_add(vh) > painter.height as usize
        {
            return;
        }
        let mut snap = Vec::with_capacity(vw * vh);
        for row in vy..vy + vh {
            let s = row * stride + vx;
            snap.extend_from_slice(&painter.pixels[s..s + vw]);
        }
        if let Some(old) = self.frame.replace(Frame::from_owned(vp_px.2, vp_px.3, snap, seq)) {
            self.recycle_frame(old);
        }
        self.committed_seq = Some(seq);
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_viewport_damage(
        &mut self,
        dst: &mut Painter,
        fonts: &mut FontSystem,
        vp: Rect,
        caret: bool,
        dark: bool,
        reduced_motion: bool,
        lang: crate::i18n::Language,
        cached_vp_seq: Option<u64>,
    ) -> ViewportDamageResult {
        let vp_x = vp.x.round().max(0.0) as u32;
        let vp_y = vp.y.round().max(0.0) as u32;
        let vp_w = vp.width.round().max(1.0) as u32;
        let vp_h = vp.height.round().max(1.0) as u32;
        let full_box = ferrum_platform::PixelBox {
            x: vp_x,
            y: vp_y,
            width: vp_w,
            height: vp_h,
        };
        if self.thread.is_none() {
            self.committed_seq = None;
            let _ = self.paint_dirty(dst, fonts, vp, caret, dark, reduced_motion, lang, None);
            return ViewportDamageResult {
                new_seq: None,
                gpu_shift: None,
                dirty_boxes: vec![full_box],
            };
        }
        self.configure(|view| {
            view.w = vp_w;
            view.h = vp_h;
            view.caret = caret;
            view.dark = dark;
            view.reduced_motion = reduced_motion;
            view.lang = lang;
        });

        let mut cur_seq = cached_vp_seq.filter(|&s| self.committed_seq == Some(s));
        // 1. If a newer full frame arrived (or we lack a cached viewport in `dst`),
        //    present the full frame first.
        let newer_full = self
            .frame
            .as_ref()
            .is_some_and(|f| cur_seq.is_none_or(|s| f.seq > s));
        let mut did_full = false;
        if newer_full || cur_seq.is_none() {
            if let Some(frame) = self.frame.as_ref() {
                if cur_seq.is_some_and(|s| frame.base_seq == s && frame.seq > s)
                    && (frame.w, frame.h) == (vp_w, vp_h)
                    && frame.apply_incremental(dst, vp)
                {
                    let frame_seq = frame.seq;
                    let shift_win = frame.scroll_shift.map(|mut sh| {
                        sh.rect.x = sh.rect.x.saturating_add(vp_x);
                        sh.rect.y = sh.rect.y.saturating_add(vp_y);
                        sh
                    });
                    let mut boxes = Vec::with_capacity(frame.dirty_spans.len());
                    for &(r0, r1) in &frame.dirty_spans {
                        if r1 > r0 {
                            boxes.push(ferrum_platform::PixelBox {
                                x: vp_x,
                                y: vp_y.saturating_add(r0),
                                width: vp_w,
                                height: r1 - r0,
                            });
                        }
                    }
                    if let Some(old) = self.frame.take() {
                        self.recycle_frame(old);
                    }
                    cur_seq = Some(frame_seq);
                    while self.pending_deltas.front().is_some_and(|d| d.seq <= frame_seq) {
                        if let Some(old) = self.pending_deltas.pop_front() {
                            self.recycle_frame(old);
                        }
                    }
                    if self.pending_deltas.is_empty() {
                        self.committed_seq = cur_seq;
                        return ViewportDamageResult {
                            new_seq: cur_seq,
                            gpu_shift: shift_win,
                            dirty_boxes: boxes,
                        };
                    }
                    did_full = true;
                } else if frame.present_dirty(dst, vp, None).is_some() {
                    let exact_dims = (frame.w, frame.h) == (vp_w, vp_h);
                    cur_seq = exact_dims.then_some(frame.seq);
                    if exact_dims && let Some(old) = self.frame.take() {
                        self.recycle_frame(old);
                    }
                    did_full = true;
                }
            }
        }

        // Discard any deltas older than or equal to `cur_seq`.
        if let Some(s) = cur_seq {
            while self.pending_deltas.front().is_some_and(|d| d.seq <= s) {
                if let Some(old) = self.pending_deltas.pop_front() {
                    self.recycle_frame(old);
                }
            }
        }

        // 2. Drain matching incremental delta chain `cur_seq -> d.seq`!
        if let Some(mut s) = cur_seq {
            if self.pending_deltas.is_empty() {
                self.committed_seq = Some(s);
                if !did_full {
                    // Viewport pixels already match the latest committed frame!
                    return ViewportDamageResult {
                        new_seq: Some(s),
                        gpu_shift: None,
                        dirty_boxes: Vec::new(),
                    };
                }
                return ViewportDamageResult {
                    new_seq: Some(s),
                    gpu_shift: None,
                    dirty_boxes: vec![full_box],
                };
            }

            let mut applied_any = false;
            let mut combined_shift: Option<ferrum_platform::GpuScrollShift> = None;
            let mut combined_spans: Vec<(u32, u32)> = Vec::new();
            let mut collapse_full_upload = did_full;

            while self
                .pending_deltas
                .front()
                .is_some_and(|d| d.base_seq == s && (d.w, d.h) == (vp_w, vp_h))
            {
                let d = self.pending_deltas.pop_front().unwrap();
                if !d.apply_incremental(dst, vp) {
                    self.recycle_frame(d);
                    collapse_full_upload = true;
                    break;
                }
                let step_shift = d.scroll_shift.filter(|sh| sh.dy != 0).map(|mut sh| {
                    sh.rect.x = sh.rect.x.saturating_add(vp_x);
                    sh.rect.y = sh.rect.y.saturating_add(vp_y);
                    sh
                });
                if !collapse_full_upload {
                    if !applied_any {
                        combined_shift = step_shift;
                        combined_spans.extend_from_slice(&d.dirty_spans);
                    } else {
                        match (combined_shift, step_shift) {
                            (_, None) => {
                                combined_spans.extend_from_slice(&d.dirty_spans);
                            }
                            (None, Some(cur_sh))
                                if cur_sh.dy.unsigned_abs() < cur_sh.rect.height =>
                            {
                                combined_spans = shift_dirty_spans_for_scroll(
                                    &combined_spans,
                                    &d.dirty_spans,
                                    cur_sh,
                                    vp_x,
                                    vp_y,
                                    vp_w,
                                    vp_h,
                                );
                                combined_shift = Some(cur_sh);
                            }
                            (Some(prev_sh), Some(cur_sh))
                                if prev_sh.rect == cur_sh.rect
                                    && (prev_sh.dy + cur_sh.dy).unsigned_abs()
                                        < prev_sh.rect.height =>
                            {
                                combined_spans = shift_dirty_spans_for_scroll(
                                    &combined_spans,
                                    &d.dirty_spans,
                                    cur_sh,
                                    vp_x,
                                    vp_y,
                                    vp_w,
                                    vp_h,
                                );
                                let next_dy = prev_sh.dy + cur_sh.dy;
                                combined_shift =
                                    (next_dy != 0).then_some(ferrum_platform::GpuScrollShift {
                                        rect: prev_sh.rect,
                                        dy: next_dy,
                                    });
                            }
                            _ => {
                                collapse_full_upload = true;
                            }
                        }
                    }
                }
                s = d.seq;
                applied_any = true;
                self.recycle_frame(d);
            }

            // Release any superseded SHM base frame lease so all 3 SHM slots stay free!
            if applied_any
                && self
                    .frame
                    .as_ref()
                    .is_some_and(|f| f.seq < s && matches!(f.pixels, FramePixels::Shm(_)))
                && let Some(old) = self.frame.take()
            {
                self.recycle_frame(old);
            }

            // If remaining deltas have a broken sequence gap, clear them and ask for a fresh full frame.
            if !self.pending_deltas.is_empty() {
                while let Some(stale) = self.pending_deltas.pop_front() {
                    self.recycle_frame(stale);
                }
                self.request_full_repaint();
            }

            self.committed_seq = Some(s);
            if !applied_any {
                return ViewportDamageResult {
                    new_seq: Some(s),
                    gpu_shift: None,
                    dirty_boxes: if did_full { vec![full_box] } else { Vec::new() },
                };
            }
            if collapse_full_upload {
                return ViewportDamageResult {
                    new_seq: Some(s),
                    gpu_shift: None,
                    dirty_boxes: vec![full_box],
                };
            }
            let spans = coalesce_row_spans(combined_spans, vp_h);
            let dirty_boxes = spans
                .into_iter()
                .map(|(r0, r1)| ferrum_platform::PixelBox {
                    x: vp_x,
                    y: vp_y.saturating_add(r0),
                    width: vp_w,
                    height: r1 - r0,
                })
                .collect();
            return ViewportDamageResult {
                new_seq: Some(s),
                gpu_shift: combined_shift,
                dirty_boxes,
            };
        }

        // 3. No cached viewport seq matched (e.g. initial load or resize while deltas were in-flight).
        if !self.pending_deltas.is_empty() {
            while let Some(stale) = self.pending_deltas.pop_front() {
                self.recycle_frame(stale);
            }
            self.request_full_repaint();
        }
        if !did_full {
            if self
                .frame
                .as_ref()
                .and_then(|f| f.present_dirty(dst, vp, None))
                .is_none()
            {
                dst.fill_rect(
                    vp.x,
                    vp.y,
                    vp.width,
                    vp.height,
                    if dark { [16, 17, 20, 255] } else { [241, 242, 245, 255] },
                );
            }
        }
        self.committed_seq = cur_seq;
        ViewportDamageResult {
            new_seq: cur_seq,
            gpu_shift: None,
            dirty_boxes: vec![full_box],
        }
    }
    pub(super) fn pointer(&self, x: f32, y: f32) -> Option<CursorIcon> {
        self.pointer
            .as_ref()
            .filter(|p| p.x == x && p.y == y)
            .map(|p| p.icon)
    }
    pub(super) fn hit(&self, x: f32, y: f32) -> Option<HitResult> {
        self.pointer
            .as_ref()
            .filter(|p| p.x == x && p.y == y)?
            .hit
            .clone()
    }
    pub(super) fn motion(&self, rect: Rect, x: f32, y: f32, m: Modifiers) -> CursorIcon {
        if self.retry_hit(rect, x, y) {
            return CursorIcon::Pointer;
        }
        self.send(Input::Move(rect, x, y, m));
        self.pointer
            .as_ref()
            .map_or(CursorIcon::Default, |p| p.icon)
    }
    pub(super) fn wheel(&self, rect: Rect, x: f32, y: f32, dx: f32, dy: f32, mods: Modifiers) {
        self.send(Input::Wheel(rect, x, y, dx, dy, mods));
    }
    fn receive(&mut self, tab: &mut Tab) -> TabAction {
        #[cfg(windows)]
        {
            let mut state = self.pipe.lock();
            if state
                .starting
                .is_some_and(|t| t.elapsed() > Duration::from_secs(12))
            {
                state.starting = None;
                state.failed = true;
                drop(state);
                self.pipe.stop();
            }
        }
        if self.thread.as_ref().is_some_and(JoinHandle::is_finished) {
            self.pipe.stop();
            let crashed = self.thread.take().unwrap().join().is_err() || self.pipe.lock().failed;
            tab.pending_requests = 0;
            self.busy.set(false);
            self.image_anim_deadline.set(None);
            self.pending_scroll_serial.set(0);
            self.top_layer = None;
            if crashed {
                let old_out = std::mem::take(&mut self.pipe.lock().output);
                drop(old_out);
                self.pointer = None;
                self.inspector = Inspector::default();
                self.saved_preserved_network.clear();
                self.provisional_nav_entry = None;
                self.inspector_received_at = None;
                self.pending_doc_net = 0;
                self.pending_bg_net = 0;
                self.work_dispatched_at.set(None);
                self.has_csp = false;
                self.pointer_captured = false;
                self.back = false;
                self.forward = false;
                self.back_same_doc = false;
                self.forward_same_doc = false;
                self.committed_url = None;
                self.matches = 0;
                self.height = None;
                self.selected = false;
                tab.interaction = InteractionState::default();
                tab.loaded_from_cache = false;
                tab.active_match = None;
                tab.favicon = None;
                tab.hovered_link = None;
                self.frame = None;
                self.pending_deltas.clear();
                self.committed_seq = None;
                self.video = None;
                self.video_dirty = false;
                self.pending_dirty_rows = None;
                tab.title = tab.language.strings().tab_crashed_title.to_owned();
                tab.tls_info = None;
                tab.http_version = None;
                tab.needs_repaint = true;
                // The renderer thread is gone; drop its reported sandboxed
                // frame scopes instead of holding them until tab close.
                tab.replace_worker_cache_scopes(Vec::new());
                return TabAction::TitleOrUrlChanged;
            }
        }
        let prev_ack = self.ack;
        let (mut out, video_visible, latest_serial) = {
            let mut state = self.pipe.lock();
            let out = std::mem::take(&mut state.output);
            self.ack = self.ack.max(out.ack);
            let now = Instant::now();
            if let Some(st) = out.status.as_ref() {
                self.busy.set(st.busy);
                self.image_anim_deadline.set(if st.busy {
                    st.image_anim_delay_ms
                        .map(|ms| (now + Duration::from_millis(ms as u64), false))
                } else {
                    None
                });
            }
            if !state.closed {
                let mut scheduled_tick = false;
                let eff_loading = out.status.as_ref().map_or(
                    tab.is_loading() || self.pending_bg_net > 0,
                    |s| s.loading || s.pending_bg_net > 0,
                );
                if !eff_loading
                    && state.view.visible
                    && self.busy.get()
                    && let Some((deadline, mut dispatched)) = self.image_anim_deadline.get()
                {
                    if !dispatched && now >= deadline {
                        state.tick = true;
                        self.last_tick.set(now);
                        dispatched = true;
                        self.image_anim_deadline.set(Some((deadline, dispatched)));
                        scheduled_tick = true;
                    } else if dispatched
                        && let Some(next) =
                            advance_tick(self.last_tick.get(), now, Duration::from_millis(100))
                    {
                        state.tick = true;
                        self.last_tick.set(next);
                        scheduled_tick = true;
                    }
                } else {
                    let interval = tick_interval(eff_loading, self.busy.get(), state.view.visible);
                    if let Some(next) = advance_tick(self.last_tick.get(), now, interval) {
                        state.tick = true;
                        self.last_tick.set(next);
                        scheduled_tick = true;
                    }
                }
                if scheduled_tick {
                    if self.ack >= state.serial {
                        state.serial = state.serial.wrapping_add(1);
                        self.work_dispatched_at.set(Some(now));
                    }
                    self.pipe.wake.notify_one();
                }
            }
            (
                out,
                state.view.visible && state.view.gpu_video,
                state.serial,
            )
        };
        self.ack = self.ack.max(out.ack);
        if self.ack >= latest_serial {
            self.work_dispatched_at.set(None);
        } else if self.ack > prev_ack {
            self.work_dispatched_at.set(Some(Instant::now()));
        }
        self.opened.append(&mut out.opened);
        self.popup_ops.append(&mut out.popup_ops);
        let mut change = false;
        if let Some(status) = out.status {
            let navigated = tab.nav_generation != status.generation
                || (tab.url != status.url && tab.url.origin() != status.url.origin());
            // A counter survives merged frame updates; it cannot replay a
            // forgotten click when the tab is restored or another page loads.
            if status.preferences_request != tab.preferences_request {
                tab.preferences_request = status.preferences_request;
                tab.preferences_pending = !navigated && status.url.scheme == "about"
                    && status.url.opaque.as_deref() == Some("settings");
            }
            change = navigated || tab.title != status.title || tab.url != status.url;
            tab.needs_repaint |= change
                || status.loading != tab.is_loading()
                || self.pending_doc_net != status.pending_doc_net
                || self.pending_bg_net != status.pending_bg_net
                || self.last_stage_timings.6 != status.telemetry_seq
                || tab.hovered_link != status.link
                || self.top_layer != status.top_layer.map(NodeId)
                || self.matches != status.matches
                || tab.active_match != status.active_match;
            if navigated {
                self.pointer = None;
                if let Some(old) = self.frame.take() {
                    self.recycle_frame(old);
                }
                while let Some(old) = self.pending_deltas.pop_front() {
                    self.recycle_frame(old);
                }
                self.committed_seq = None;
                self.video = None;
                self.video_dirty = false;
                self.pending_dirty_rows = None;
                self.pending_scroll_serial.set(0);
                tab.favicon = None;
                self.inspector.rows.clear();
                self.inspector.node = None;
                self.inspector.computed.clear();
                self.inspector.console.clear();
                self.inspector.perf = None;
                if self.preserve_net_log {
                    let elapsed_ms = self.net_snapshot_elapsed_ms(Instant::now());
                    let keep_from_current: Vec<NetLogEntry> = self
                        .inspector
                        .network
                        .iter()
                        .filter(|e| (e.id & BROKER_PROVISIONAL_ID_BIT) == 0)
                        .cloned()
                        .collect();
                    if !keep_from_current.is_empty() {
                        // A full document replacement (`navigated == true`) tears down the
                        // outgoing document (and swaps child processes on Windows even for
                        // same-origin navigations), so finalize any active outgoing rows as
                        // `Canceled` instead of leaving them `Pending`/`Streaming` forever.
                        self.fold_into_preserved_network(keep_from_current, true, elapsed_ms);
                    }
                } else if out.inspector.as_ref().is_some_and(|i| i.network_collected) {
                    self.inspector.network.clear();
                }
            }
            if !status.loading {
                self.clear_provisional_nav_entry();
            }
            self.pending_doc_net = status.pending_doc_net;
            self.pending_bg_net = status.pending_bg_net;
            self.last_stage_timings = (
                status.cum_js_us,
                status.cum_style_us,
                status.cum_layout_us,
                status.cum_paint_us,
                status.scroll_blit_hit,
                status.dirty_pixels_pct,
                status.telemetry_seq,
                status.renderer_epoch,
            );
            tab.title = status.title;
            tab.window_name = status.window_name;
            tab.nav_generation = status.generation;
            // The worker-thread renderer may restore a parked document from
            // its in-process page cache and publish an older generation. Keep
            // this shell's allocator above every generation already published
            // by the renderer. The Windows process renderer never serves that
            // cache (one fresh process per document), so this is a safety
            // high-water mark for threaded tabs only.
            tab.next_document_generation = tab
                .next_document_generation
                .max(status.generation.wrapping_add(1));
            tab.url = status.url;
            tab.resolve_base_url = status.base;
            tab.tls_info = status.tls;
            tab.http_version = status.version;
            tab.loaded_from_cache = status.from_cache;
            tab.pending_requests = usize::from(status.loading);
            tab.interaction.focused = status.focused.map(NodeId);
            tab.hovered_link = status.link;
            tab.replace_worker_cache_scopes(status.cache_scopes);
            if navigated || self.ack >= self.pending_scroll_serial.get() {
                (tab.scroll_x, tab.scroll_y) = status.scroll;
            } else {
                tab.scroll_x = status.scroll.0;
            }
            tab.zoom = status.zoom;
            tab.active_match = status.active_match;
            self.height = status.height;
            self.has_csp = status.has_csp;
            self.selected = status.selected;
            self.pointer_captured = status.pointer_captured;
            self.matches = status.matches;
            (self.back, self.forward) = (status.back, status.forward);
            (self.back_same_doc, self.forward_same_doc) =
                (status.back_same_doc, status.forward_same_doc);
            self.committed_url = Some(tab.url.clone());
            if self.ack >= self.suppress_fullscreen {
                self.top_layer = status.top_layer.map(NodeId);
            }
        }
        if let Some(icon) = out.icon {
            tab.favicon = icon;
            tab.needs_repaint = true;
            change = true;
        }
        if let Some(cursor) = out.pointer {
            self.pointer = Some(cursor);
        }
        if out.context.is_some() {
            tab.context_reply = out.context;
        }
        if let Some(mut inspector) = out.inspector {
            if self.ack < self.suppress_console {
                inspector.console.clear();
            }
            if inspector.network_collected {
                if self.ack < self.suppress_network {
                    inspector.network.retain(|e| e.state.is_active());
                } else {
                    self.provisional_nav_entry = None;
                    if self.preserve_net_log && !self.saved_preserved_network.is_empty() {
                        // Drop any synthetic broker-provisional Canceled Document row whose
                        // URL was also recorded directly by the renderer's own MainDocument task.
                        let mut merged: Vec<NetLogEntry> = self
                            .saved_preserved_network
                            .iter()
                            .filter(|m| {
                                !((m.id & BROKER_PROVISIONAL_ID_BIT) != 0
                                    && m.kind == NetInitiatorKind::Document
                                    && inspector.network.iter().any(|e| {
                                        e.kind == NetInitiatorKind::Document && e.url == m.url
                                    }))
                            })
                            .cloned()
                            .collect();
                        for entry in inspector.network {
                            if entry.id != 0
                                && let Some(existing) =
                                    merged.iter_mut().find(|m| m.id == entry.id)
                            {
                                *existing = entry;
                            } else {
                                merged.push(entry);
                            }
                        }
                        Inspector::trim_network_entries(
                            &mut merged,
                            crate::tab::inspector::MAX_INSPECTOR_NET_ROWS,
                        );
                        inspector.network = merged;
                    }
                }
                self.inspector_received_at = Some(Instant::now());
            } else {
                inspector.network = std::mem::take(&mut self.inspector.network);
                inspector.network_collected = self.inspector.network_collected;
            }
            if self.ack < self.suppress_perf
                && let Some(perf) = &mut inspector.perf
            {
                perf.long_tasks.clear();
            }
            self.inspector = inspector;
            tab.needs_repaint = true;
        }
        if let Some(frame) = out.frame {
            self.video_shift_y = frame.video_shift_y;
            let frame_seq = frame.seq;
            let new_dirty = if frame.scroll_shift.is_some() {
                (0, frame.h)
            } else {
                (frame.dirty_y0, frame.dirty_y1)
            };
            let same_dims = self
                .frame
                .as_ref()
                .is_some_and(|old| old.w == frame.w && old.h == frame.h);
            self.pending_dirty_rows = if same_dims {
                match self.pending_dirty_rows {
                    Some((a, b)) => Some((a.min(new_dirty.0), b.max(new_dirty.1))),
                    None => Some(new_dirty),
                }
            } else {
                Some((0, frame.h))
            };
            if let Some(old) = self.frame.replace(frame) {
                self.recycle_frame(old);
            }
            while self.pending_deltas.front().is_some_and(|d| d.seq <= frame_seq) {
                if let Some(old) = self.pending_deltas.pop_front() {
                    self.recycle_frame(old);
                }
            }
            for d in out.deltas.drain(..) {
                if d.seq > frame_seq {
                    if d.scroll_shift.is_some() {
                        self.pending_dirty_rows = Some((0, d.h));
                    } else {
                        let dr = (d.dirty_y0, d.dirty_y1);
                        self.pending_dirty_rows = match self.pending_dirty_rows {
                            Some((a, b)) => Some((a.min(dr.0), b.max(dr.1))),
                            None => Some(dr),
                        };
                    }
                    self.pending_deltas.push_back(d);
                } else {
                    self.recycle_frame(d);
                }
            }
            tab.needs_repaint = true;
        } else if !out.deltas.is_empty() {
            for d in out.deltas.drain(..) {
                if d.scroll_shift.is_some() {
                    self.pending_dirty_rows = Some((0, d.h));
                } else {
                    let dr = (d.dirty_y0, d.dirty_y1);
                    self.pending_dirty_rows = match self.pending_dirty_rows {
                        Some((a, b)) => Some((a.min(dr.0), b.max(dr.1))),
                        None => Some(dr),
                    };
                }
                self.pending_deltas.push_back(d);
            }
            tab.needs_repaint = true;
        }
        if let Some(video_opt) = out.video {
            match video_opt {
                Some(layer) => {
                    self.video = Some(PresentedVideo::receive(layer, self.video.as_mut()));
                    self.video_dirty = true;
                }
                None => {
                    if self.video.take().is_some() {
                        tab.needs_repaint = true;
                    }
                    self.video_dirty = false;
                }
            }
        }
        if !video_visible && let Some(video) = &mut self.video {
            video.suspend();
        }
        if change {
            TabAction::TitleOrUrlChanged
        } else {
            TabAction::None
        }
    }
    fn active(&self) -> bool {
        let state = self.pipe.lock();
        !state.closed
            && (self.busy.get() && state.view.visible
                || self.ack < state.serial
                || self.video_dirty
                || !self.pending_deltas.is_empty()
                || state.output.frame.is_some()
                || !state.output.deltas.is_empty()
                || state.output.video.is_some()
                || state.output.context.is_some()
                || !state.output.opened.is_empty()
                || !state.output.popup_ops.is_empty())
    }
}

fn image_anim_delay_ms(tab: &Tab, now: Instant) -> Option<u32> {
    if tab.has_fast_active_work() {
        return None;
    }
    let deadline = tab.next_image_animation_deadline()?;
    let mut rem = deadline.saturating_duration_since(now);
    if let Some(timer_rem) = tab.next_js_timer_delay() {
        rem = rem.min(timer_rem);
    }
    let ms = rem
        .as_secs()
        .saturating_mul(1000)
        .saturating_add(u64::from(rem.subsec_nanos().div_ceil(1_000_000)));
    Some(ms.min(u32::MAX as u64) as u32)
}

fn next_tick_wait(
    loading: bool,
    busy: bool,
    visible: bool,
    image_anim_deadline: Option<(Instant, bool)>,
    last_tick: Instant,
    now: Instant,
) -> Duration {
    if !loading && visible && busy {
        if let Some((deadline, dispatched)) = image_anim_deadline {
            return if dispatched {
                Duration::from_millis(100).saturating_sub(now.saturating_duration_since(last_tick))
            } else {
                deadline.saturating_duration_since(now)
            };
        }
    }
    let interval = tick_interval(loading, busy, visible);
    interval.saturating_sub(now.saturating_duration_since(last_tick))
}

fn tick_interval(loading: bool, busy: bool, visible: bool) -> Duration {
    if loading {
        Duration::from_millis(12)
    } else if busy && visible {
        ferrum_platform::frame_interval()
    } else if busy || visible {
        Duration::from_millis(100)
    } else {
        Duration::from_millis(250)
    }
}

fn advance_tick(last: Instant, now: Instant, interval: Duration) -> Option<Instant> {
    let elapsed = now.saturating_duration_since(last);
    // Account for normal scheduling jitter without accumulating drift, and
    // discard missed deadlines after a slow frame instead of bursting ticks.
    (elapsed >= interval).then(|| if elapsed < interval * 2 { last + interval } else { now })
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct PaintSig {
    w: u32,
    h: u32,
    nav_gen: u64,
    scroll_x: u32,
    scroll_y: u32,
    zoom: u32,
    elem_scroll_hash: u64,
    caret: bool,
    dark: bool,
    reduced_motion: bool,
}

fn paint_sig(tab: &Tab, view: View) -> PaintSig {
    let mut elem_hash = tab.elem_scroll_y.len() as u64;
    for (&id, &v) in &tab.elem_scroll_x {
        let key = (id.0 as u64).wrapping_mul(0x94D0_49BB_1331_11EB)
            ^ (v.to_bits() as u64).wrapping_mul(0xD6E8_FEB8_6659_FD93);
        elem_hash ^= key.rotate_left(((id.0 + 17) & 63) as u32);
    }
    for (&id, &v) in &tab.elem_scroll_y {
        let k = (id.0 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ (v.to_bits() as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        elem_hash ^= k.rotate_left((id.0 & 63) as u32);
    }
    PaintSig {
        w: view.w,
        h: view.h,
        nav_gen: tab.nav_generation,
        scroll_x: tab.scroll_x.to_bits(),
        scroll_y: tab.scroll_y.to_bits(),
        zoom: tab.zoom.to_bits(),
        elem_scroll_hash: elem_hash,
        caret: view.caret && tab.interaction.focused.is_some(),
        dark: view.dark,
        reduced_motion: view.reduced_motion,
    }
}

fn union_opt_rect(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    match (a, b) {
        (None, other) | (other, None) => other,
        (Some(r1), Some(r2)) => {
            if r1.width <= 0.0 || r1.height <= 0.0 {
                return Some(r2);
            }
            if r2.width <= 0.0 || r2.height <= 0.0 {
                return Some(r1);
            }
            let x0 = r1.x.min(r2.x);
            let y0 = r1.y.min(r2.y);
            let x1 = (r1.x + r1.width).max(r2.x + r2.width);
            let y1 = (r1.y + r1.height).max(r2.y + r2.height);
            Some(Rect {
                x: x0,
                y: y0,
                width: (x1 - x0).max(0.0),
                height: (y1 - y0).max(0.0),
            })
        }
    }
}

struct Renderer {
    pipe: Arc<Pipe>,
    tab: Tab,
    store: BrowserStorage,
    fonts: FontSystem,
    painter: Painter,
    last: Option<View>,
    icon: Option<(u64, usize)>,
    sticky_media_activated: bool,
    activated_gen: Option<u64>,
    waker_attached_gen: Option<u64>,
    clean_bufs: Vec<(usize, Option<Rect>)>,
    last_paint_sig: PaintSig,
    last_overlay_geom: Option<(Rect, Rect)>,
    last_overlay_serial: Option<u64>,
    had_video_overlay: bool,
    /// `(player_id, dst_rect, clip_rect)` for the decoupled GPU video pump.
    #[cfg(windows)]
    video_target: Option<(u64, Rect, Rect)>,
    last_scroll_input: Option<Instant>,
    last_wheel_point: Option<(Rect, f32, f32)>,
    last_scroll_service: Option<Instant>,
    next_frame_seq: u64,
    last_committed_buf: Option<(usize, u64, u32, u32, u64)>,
    last_net_gen: u64,
    last_telemetry_seq: u32,
    last_inspector_panel: Option<DevToolsTab>,
    last_inspector_at: Option<Instant>,
    last_window_name: Option<String>,
    /// Ephemeral cache scopes reported in the last `Status`, so any change in
    /// the renderer's sandboxed-frame tree is published to the UI shell.
    last_cache_scopes: Vec<u64>,
}
impl Drop for Renderer {
    fn drop(&mut self) {
        // The frame tree lives here, not in the UI shell: release the
        // ephemeral scopes of sandboxed descendants before the renderer
        // exits (also during a panic unwind in the renderer thread).
        self.tab.release_ephemeral_cache_scopes();
    }
}
impl Renderer {
    #[allow(clippy::too_many_arguments)]
    fn new(
        pipe: Arc<Pipe>,
        id: u32,
        url: Url,
        http: HttpClient,
        store: BrowserStorage,
        initial: View,
        user_activated: bool,
        popup: TabPopupInit,
        session_storage: Option<ferrum_js::StorageNamespace>,
    ) -> Self {
        let mut tab = Tab::empty(id, url, http, &store, initial.w as f32, initial.h as f32);
        tab.queue.has_frame_loop = true;
        if let Some(session) = session_storage {
            tab.session_storage = session;
        }
        tab.apply_popup_init(popup);
        tab.set_reduced_motion(initial.reduced_motion);
        tab.set_preserve_net_log(initial.preserve_net_log);
        tab.set_smooth_wheel_enabled(true);
        tab.set_gpu_video_overlay_enabled(initial.gpu_video);
        let weak = Arc::downgrade(&pipe);
        tab.set_net_waker(Arc::new(move || {
            if let Some(pipe) = weak.upgrade() {
                let mut state = pipe.lock();
                if !state.closed {
                    state.tick = true;
                    pipe.wake.notify_one();
                }
            }
        }));
        let last_window_name = tab.window_name.clone();
        Self {
            pipe,
            tab,
            store,
            fonts: FontSystem::new(),
            painter: Painter::new(1, 1),
            last: None,
            icon: None,
            sticky_media_activated: user_activated,
            activated_gen: None,
            waker_attached_gen: None,
            clean_bufs: Vec::new(),
            last_paint_sig: PaintSig::default(),
            last_overlay_geom: None,
            last_overlay_serial: None,
            had_video_overlay: false,
            #[cfg(windows)]
            video_target: None,
            last_scroll_input: None,
            last_wheel_point: None,
            last_scroll_service: None,
            next_frame_seq: 1,
            last_committed_buf: None,
            last_net_gen: 0,
            last_telemetry_seq: 0,
            last_inspector_panel: None,
            last_inspector_at: None,
            last_window_name,
            last_cache_scopes: Vec::new(),
        }
    }
    fn attach_media_waker(&mut self) {
        if self.waker_attached_gen != Some(self.tab.nav_generation)
            && let Some(js) = &mut self.tab.js
        {
            let weak = Arc::downgrade(&self.pipe);
            js.set_media_waker(Arc::new(move || {
                if let Some(pipe) = weak.upgrade() {
                    let mut state = pipe.lock();
                    if !state.closed {
                        state.tick = true;
                        pipe.wake.notify_one();
                    }
                }
            }));
            self.waker_attached_gen = Some(self.tab.nav_generation);
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn start(
        pipe: Arc<Pipe>,
        id: u32,
        url: Url,
        http: HttpClient,
        store: BrowserStorage,
        initial: View,
        popup: TabPopupInit,
        session_storage: ferrum_js::StorageNamespace,
    ) {
        let mut page = Self::new(
            pipe.clone(),
            id,
            url,
            http,
            store,
            initial,
            false,
            popup,
            Some(session_storage),
        );
        while let Some(work) = pipe.work() {
            pipe.interrupt.run(work.version, || page.render(work));
        }
        page.store.flush_local_storage();
    }
    fn render(&mut self, work: Work) {
        self.render_with_scroll(work, false, |_| {});
    }
    fn render_with_scroll(&mut self, work: Work, previewed: bool, finish_scroll: impl FnOnce(&mut Tab)) {
        let Work {
            view,
            input,
            video_gaps,
            version,
            serial,
            force_full_paint,
        } = work;
        if force_full_paint || previewed {
            self.tab.retained_scroll_bufs.clear();
            self.tab.needs_repaint = true;
        }
        let wheel_input = input.iter().any(|ev| matches!(ev, Input::Wheel(..)));
        let interactive = input.iter().any(Input::requests_yield);
        let mut has_scroll_input = input
            .iter()
            .any(|ev| matches!(ev, Input::Wheel(..) | Input::Scroll(..)));
        let has_non_scroll_task = input.iter().any(|ev| match ev {
            Input::Task(Command::ScrollBy(..)) => false,
            Input::Task(Command::KeyDown(
                Key::Down | Key::Up | Key::PageDown | Key::PageUp | Key::Space | Key::Home | Key::End,
                _,
                _,
                mods,
                _,
            )) if !mods.ctrl && !mods.alt => false,
            Input::Task(..) => true,
            _ => false,
        });
        let pre_scroll = (self.tab.scroll_x, self.tab.scroll_y);
        let resized = self.last.is_some_and(|prev| (prev.w, prev.h) != (view.w, view.h));
        if resized || has_non_scroll_task {
            self.last_wheel_point = None;
        }
        let changed = self.last.is_none_or(|prev| {
            let mut a = prev;
            let mut b = view;
            // Caret blink phase only affects pages with an actively focused control;
            // ignore spurious blink flips so retained scroll-blit buffers stay hot!
            if self.tab.interaction.focused.is_none() {
                a.caret = false;
                b.caret = false;
            }
            a != b
        });
        let mut report = changed || !input.is_empty();
        let mut pointer = None;
        let mut opened = VecDeque::new();
        let mut popup_ops = VecDeque::new();
        let tab = &mut self.tab;
        // Delivery can race a hide or a fallback. These are gaps already
        // confirmed while visible, so retain them for the same document.
        if !video_gaps.is_empty() && let Some(js) = &mut tab.js {
            for (generation, previous, current) in video_gaps {
                if generation == tab.nav_generation {
                    js.note_video_submission_gap(previous, current);
                }
            }
        }
        let old = (
            tab.nav_generation,
            tab.is_loading(),
            tab.fullscreen_element(),
        );
        let previous_busy = tab.has_active_work();
        let previous_anim_deadline = tab.next_image_animation_deadline();
        if tab.preserve_net_log != view.preserve_net_log {
            tab.set_preserve_net_log(view.preserve_net_log);
        }
        if changed {
            tab.set_page_activity(view.visible, view.focused);
            tab.set_gpu_video_overlay_enabled(view.gpu_video);
            self.store.settings.dark_mode = view.dark;
            if tab.reduced_motion != view.reduced_motion {
                tab.set_reduced_motion(view.reduced_motion);
            }
            if self.store.settings.language != view.lang {
                self.store.settings.language = view.lang;
                tab.set_language(view.lang);
            }
            tab.set_viewport(view.w as f32, view.h as f32, view.dark);
            if view.visible {
                tab.needs_repaint = true;
            }
        }
        if has_scroll_input {
            tab.note_active_scroll_gesture(Duration::from_millis(120));
        }
        for command in input {
            if version != self.pipe.interrupt.version() {
                return;
            }
            if view.visible && view.focused {
                match &command {
                    Input::Task(Command::MouseDown(_, MouseButton::Left, ..)) => {
                        self.sticky_media_activated = true;
                    }
                    Input::Task(Command::KeyDown(key, _, _, mods, _))
                        if !mods.ctrl && !mods.alt && *key != Key::Escape =>
                    {
                        self.sticky_media_activated = true;
                    }
                    _ => {}
                }
            }
            match command {
                Input::Task(task) => {
                    let dev_cmd = matches!(
                        task,
                        Command::ClearConsole | Command::ClearNetLog | Command::ClearPerfLog
                    );
                    let pre_gen = tab.nav_generation;
                    match task.run(tab, &mut self.store, &mut self.fonts) {
                        TabAction::OpenNewTab(req) => opened.push_back((pre_gen, req, true)),
                        TabAction::TitleOrUrlChanged => report = true,
                        _ => {}
                    }
                    opened.extend(tab.opened_by_page());
                    popup_ops.extend(tab.take_popup_ops());
                    if dev_cmd {
                        report = true;
                    }
                }
                Input::Move(rect, x, y, m) => {
                    let (icon, hit) = tab.handle_mouse_move_with_hit(rect, x, y, m, &mut self.fonts);
                    pointer = Some(Cursor { x, y, icon, hit });
                }
                Input::Wheel(rect, x, y, dx, dy, mods) => {
                    self.last_wheel_point = (dx == 0. && !mods.ctrl && !mods.shift && !mods.alt)
                        .then_some((rect, x, y));
                    // The compositor never consumes the queue. Apply the live
                    // wheel default once, with fresh targeting and cancellation.
                    // A second easing pass would rewind the presented preview.
                    let old_y = tab.scroll_y;
                    tab.scroll_at_with_modifiers(rect, x, y, dx, dy, mods);
                    if previewed && dx == 0. && tab.scroll_y != old_y {
                        // Let add_for_target combine any outstanding root
                        // travel first. A reversal discards only the previous
                        // direction, and a cancelled event has no tail.
                        tab.settle_previewed_root();
                    }
                }
                Input::Scroll(pos) => tab.set_scroll_position(pos),
                Input::Leave => tab.leave_fullscreen(),
            }
        }
        if version != self.pipe.interrupt.version() {
            return;
        }
        if (tab.scroll_x, tab.scroll_y) != pre_scroll && !has_non_scroll_task {
            has_scroll_input = true;
        }
        if !has_non_scroll_task && tab.advance_smooth_scroll(std::time::Instant::now()) {
            has_scroll_input = true;
        }
        let now = Instant::now();
        let continuing_scroll = self.last_scroll_input
            .is_some_and(|t| now.duration_since(t) < Duration::from_millis(120));
        if has_scroll_input {
            if !continuing_scroll {
                self.last_scroll_service = Some(now);
            }
            self.last_scroll_input = Some(now);
        }
        // While a wheel/scroll gesture is active, run the lightweight scroll tick
        // (CSS/WAAPI animations, budgeted rAF, IntersectionObserver/ResizeObserver,
        // and playing media) while deferring heavy setTimeout/idle hydration work;
        // non-transient input commands (clicks, keys, navigation) still run the full tick.
        let scroll_gesture = !has_non_scroll_task && (has_scroll_input || continuing_scroll);
        if self.sticky_media_activated
            && self.activated_gen != Some(tab.nav_generation)
            && let Some(js) = &mut tab.js
        {
            js.restore_media_activation();
            self.activated_gen = Some(tab.nav_generation);
        }
        self.attach_media_waker();
        let tab = &mut self.tab;
        let pre_tick_gen = tab.nav_generation;
        // Present a real change of scroll position before starting the next
        // download callback. The wheel default action has already run, so
        // cancelable listeners and nested scroll routing still take precedence.
        // An input-only burst must not starve observers, media or requests.
        let moved = (tab.scroll_x, tab.scroll_y) != pre_scroll;
        let can_present = scroll_gesture && view.visible && !changed
            && !tab.needs_style_and_layout && tab.layout.is_some();
        let service_due = self.last_scroll_service.is_none_or(|last| {
            now.duration_since(last) >= Duration::from_millis(48)
        });
        let present_scroll = can_present && moved && !service_due;
        // Taking wheel input retires the previous compositor scene. Even
        // when a timer is already due, publish the new one before entering
        // JS. The next turn services the document with that scene armed.
        let commit_wheel = can_present && wheel_input && (moved || previewed);
        let tick_action = if commit_wheel {
            tab.deferred_tick_work = true;
            TabAction::None
        } else if present_scroll {
            tab.tick_input_frame(&mut self.store, true)
        } else if scroll_gesture || (resized && !has_non_scroll_task && tab.layout.is_some()) {
            let action = tab.tick_input(&mut self.store);
            self.last_scroll_service = Some(Instant::now());
            action
        } else {
            tab.tick(&mut self.store)
        };
        match tick_action {
            TabAction::OpenNewTab(req) => opened.push_back((pre_tick_gen, req, false)),
            TabAction::TitleOrUrlChanged => report = true,
            _ => {}
        }
        opened.extend(tab.opened_by_page());
        popup_ops.extend(tab.take_popup_ops());
        if version != self.pipe.interrupt.version() {
            return;
        }
        finish_scroll(tab);
        let skip_stale_paint =
            !interactive && !has_scroll_input && self.pipe.interrupt.is_yield_requested();
        if self.sticky_media_activated
            && self.activated_gen != Some(tab.nav_generation)
            && let Some(js) = &mut tab.js
        {
            js.restore_media_activation();
            self.activated_gen = Some(tab.nav_generation);
        }
        self.attach_media_waker();
        let tab = &mut self.tab;
        if tab.hover_style_dirty && !tab.needs_style_and_layout {
            tab.apply_hover_styles();
        }
        let mut frame = None;
        let mut video_update: Option<Option<VideoLayer>> = None;
        // Let new input supersede a background frame. Always finish painting
        // input already handled so sustained typing still makes progress.
        if !skip_stale_paint
            && view.visible
            && tab.needs_repaint
            && (view.w as usize).saturating_mul(view.h as usize) <= MAX_PIXELS
        {
            let viewport = Rect {
                x: 0.,
                y: 0.,
                width: view.w as f32,
                height: view.h as f32,
            };
            let sig = paint_sig(tab, view);
            let pre_overlay = if view.gpu_video {
                tab.active_gpu_video_overlay(viewport)
            } else {
                None
            };
            let pre_geom = pre_overlay.as_ref().map(|o| (o.dst_rect, o.clip_rect));
            let same_overlay_geom = pre_geom.is_some() && pre_geom == self.last_overlay_geom;

            if let Some(ov) = pre_overlay
                && !changed
                && sig == self.last_paint_sig
                && same_overlay_geom
                && !self.clean_bufs.is_empty()
                && tab.is_video_overlay_only_update()
            {
                // GPU NV12 video-only fast path: the punched webpage hole is already
                // resident on the GPU — skip CPU DOM repaint & webpage SHM upload!
                tab.video_only_nodes.clear();
                tab.needs_repaint = false;
                if let Some(js) = &mut tab.js {
                    js.record_paint();
                }
                #[cfg(windows)]
                {
                    self.video_target = Some((ov.frame.serial >> 40, ov.dst_rect, ov.clip_rect));
                }
                if self.last_overlay_serial != Some(ov.frame.serial) || !self.had_video_overlay {
                    self.last_overlay_serial = Some(ov.frame.serial);
                    self.had_video_overlay = true;
                    video_update = Some(Some(VideoLayer {
                        dst_rect: ov.dst_rect,
                        clip_rect: ov.clip_rect,
                        planes: VideoPlanes::Owned(ov.frame),
                    }));
                }
            } else {
                if pre_geom != self.last_overlay_geom {
                    self.clean_bufs.clear();
                }
                let video_dirty = if !changed && sig == self.last_paint_sig {
                    tab.video_dirty_rect(viewport)
                } else {
                    None
                };
                let video_rect_empty =
                    video_dirty.is_some_and(|r| r.width <= 0.0 || r.height <= 0.0);
                if video_rect_empty && !self.clean_bufs.is_empty() && !self.had_video_overlay {
                    tab.video_only_nodes.clear();
                    tab.needs_repaint = false;
                    if let Some(js) = &mut tab.js {
                        js.record_paint();
                    }
                } else {
                    let painter = &mut self.painter;
                    painter.pixels = std::mem::take(&mut self.pipe.lock().spare);
                    let expected_len = (view.w as usize).saturating_mul(view.h as usize);
                    let spare_ptr = if painter.pixels.len() == expected_len {
                        Some(painter.pixels.as_ptr() as usize)
                    } else {
                        None
                    };
                    painter.resize(view.w, view.h);
                    painter.pixels.resize(expected_len, 0xffffffff);
                    let buf_ptr = painter.pixels.as_ptr() as usize;
                    let clean_entry = if video_dirty.is_some() && spare_ptr == Some(buf_ptr) {
                        self.clean_bufs.iter().position(|(p, _)| *p == buf_ptr)
                    } else {
                        None
                    };
                    let partial_dirty = clean_entry
                        .and_then(|idx| union_opt_rect(video_dirty, self.clean_bufs[idx].1));
                    let did_partial =
                        tab.paint_ex(painter, &mut self.fonts, viewport, view.caret, partial_dirty);
                    tab.needs_repaint = false;
                    let final_ptr = painter.pixels.as_ptr() as usize;
                    if did_partial {
                        for (p, pending) in &mut self.clean_bufs {
                            if *p == final_ptr {
                                *pending = None;
                            } else {
                                *pending = union_opt_rect(*pending, video_dirty);
                            }
                        }
                    } else if video_dirty.is_some() && !changed && sig == self.last_paint_sig {
                        for (p, pending) in &mut self.clean_bufs {
                            if *p != final_ptr {
                                *pending = union_opt_rect(*pending, video_dirty);
                            }
                        }
                        if let Some(pos) = self.clean_bufs.iter().position(|(p, _)| *p == final_ptr)
                        {
                            self.clean_bufs[pos].1 = None;
                        } else {
                            if self.clean_bufs.len() >= 4 {
                                self.clean_bufs.remove(0);
                            }
                            self.clean_bufs.push((final_ptr, None));
                        }
                    } else {
                        self.clean_bufs.clear();
                        self.last_paint_sig = sig;
                        self.clean_bufs.push((final_ptr, None));
                    }
                    let seq = self.next_frame_seq;
                    self.next_frame_seq = self.next_frame_seq.wrapping_add(1).max(1);
                    let is_inc = !force_full_paint
                        && !did_partial
                        && tab.last_paint_damage.incremental
                        && spare_ptr == Some(final_ptr)
                        && self.last_committed_buf.is_some_and(|(p, _, pw, ph, pgen)| {
                            p == final_ptr
                                && pw == view.w
                                && ph == view.h
                                && pgen == tab.nav_generation
                        });
                    let base_seq = if is_inc {
                        self.last_committed_buf.map_or(0, |(_, prev_seq, ..)| prev_seq)
                    } else {
                        0
                    };
                    let (scroll_shift, dirty_spans) = if base_seq > 0 {
                        (
                            tab.last_paint_damage.scroll_shift,
                            tab.last_paint_damage.dirty_spans.clone(),
                        )
                    } else if did_partial
                        && let Some(dr) = partial_dirty
                    {
                        let y0 = (dr.y.floor().max(0.0) as u32).min(view.h);
                        let y1 = ((dr.y + dr.height).ceil().max(0.0) as u32).min(view.h);
                        (None, vec![(y0, y1)])
                    } else {
                        (None, vec![(0, view.h)])
                    };
                    self.last_committed_buf =
                        Some((final_ptr, seq, view.w, view.h, tab.nav_generation));
                    frame = Some(Frame::from_owned_damage(
                        view.w,
                        view.h,
                        std::mem::take(&mut painter.pixels),
                        seq,
                        base_seq,
                        scroll_shift,
                        dirty_spans,
                    ));

                    // Re-query overlay after `paint_ex` (which runs `ensure_layout` on first paint).
                    let post_overlay = if view.gpu_video {
                        tab.active_gpu_video_overlay(viewport)
                    } else {
                        None
                    };
                    match post_overlay {
                        Some(ov) => {
                            self.last_overlay_geom = Some((ov.dst_rect, ov.clip_rect));
                            self.last_overlay_serial = Some(ov.frame.serial);
                            self.had_video_overlay = true;
                            #[cfg(windows)]
                            {
                                self.video_target = Some((
                                    ov.frame.serial >> 40,
                                    ov.dst_rect,
                                    ov.clip_rect,
                                ));
                            }
                            video_update = Some(Some(VideoLayer {
                                dst_rect: ov.dst_rect,
                                clip_rect: ov.clip_rect,
                                planes: VideoPlanes::Owned(ov.frame),
                            }));
                        }
                        None => {
                            self.last_overlay_geom = None;
                            self.last_overlay_serial = None;
                            #[cfg(windows)]
                            {
                                self.video_target = None;
                            }
                            if self.had_video_overlay {
                                self.had_video_overlay = false;
                                video_update = Some(None);
                            }
                        }
                    }
                }
            }
        }
        let icon = tab
            .favicon
            .as_ref()
            .map(|i| (tab.nav_generation, i.data.as_ptr() as usize));
        let favicon = if icon != self.icon {
            // Only tiny thumbnails cross into the tab strip.
            Some(
                tab.favicon
                    .as_ref()
                    .filter(|image| image.data.len() <= 4 * 1024 * 1024)
                    .cloned(),
            )
        } else {
            None
        };
        let now = Instant::now();
        let net_gen = tab.combined_net_activity_gen();
        let net_changed = net_gen != self.last_net_gen;
        self.last_net_gen = net_gen;
        let cur_tel_seq = tab.tree_stage_timings().6;
        let tel_changed = cur_tel_seq != self.last_telemetry_seq;
        self.last_telemetry_seq = cur_tel_seq;
        let active_net = tab.active_network_counts() != (0, 0);
        let panel_changed = view.panel != self.last_inspector_panel;
        self.last_inspector_panel = view.panel;
        let periodic_inspector_due = view.visible
            && view.panel.is_some()
            && (active_net
                || (view.panel == Some(DevToolsTab::Performance)
                    && (tel_changed || tab.has_active_work())))
            && self
                .last_inspector_at
                .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(250));
        let cur_win_name = tab.current_window_name();
        let win_name_changed = cur_win_name != self.last_window_name;
        if win_name_changed {
            self.last_window_name = cur_win_name;
        }
        // A sandboxed iframe can appear or disappear without a paint or
        // loading-state change; publish its ephemeral cache scopes to the UI
        // shell so closing the tab can release them.
        let cache_scopes = tab.ephemeral_cache_scopes();
        if cache_scopes != self.last_cache_scopes {
            self.last_cache_scopes = cache_scopes;
            report = true;
        }
        report |=
            old != (
                tab.nav_generation,
                tab.is_loading(),
                tab.fullscreen_element(),
            ) || previous_busy != tab.has_active_work()
                || previous_anim_deadline != tab.next_image_animation_deadline()
                || (tab.has_active_image_animations() && !tab.has_fast_active_work())
                || frame.is_some()
                || favicon.is_some()
                || net_changed
                || win_name_changed
                || (view.visible && view.panel.is_some() && tel_changed)
                || panel_changed
                || periodic_inspector_due;
        let status = report.then(|| Status::new(tab));
        let context = tab.context_reply.take().filter(|_| old.0 == tab.nav_generation);
        let want_inspector = (view.visible
            && view.panel.is_some()
            && (report || panel_changed || net_changed || periodic_inspector_due))
            || (tab.preserve_net_log && net_changed);
        let inspector = if want_inspector {
            let panel = view.panel.unwrap_or(DevToolsTab::Network);
            self.last_inspector_at = Some(now);
            Some(Inspector::collect(tab, panel))
        } else {
            None
        };
        let should_wake = {
            let mut state = self.pipe.lock();
            if state.closed || version != self.pipe.interrupt.version() {
                return;
            }
            self.last = Some(view);
            self.icon = icon;
            state.tick |= commit_wheel;
            if commit_wheel && service_due {
                state.after_wheel = Some((view, version, serial));
            }
            let out = &mut state.output;
            out.ack = serial;
            if old.0 != tab.nav_generation {
                out.frame = None;
                out.deltas.clear();
                out.video = Some(None);
                out.pointer = None;
                out.context = None;
                out.inspector = None;
                self.last_committed_buf = None;
                self.last_overlay_geom = None;
                self.last_overlay_serial = None;
                self.had_video_overlay = false;
                #[cfg(windows)]
                {
                    self.video_target = None;
                }
            }
            let interesting = status.is_some()
                || favicon.is_some()
                || pointer.is_some()
                || context.is_some()
                || inspector.is_some()
                || !opened.is_empty()
                || !popup_ops.is_empty()
                || frame.is_some()
                || video_update.is_some();
            if status.is_some() {
                out.status = status;
            }
            if favicon.is_some() {
                out.icon = favicon;
            }
            if pointer.is_some() {
                out.pointer = pointer;
            }
            if context.is_some() {
                out.context = context;
            }
            if let Some(mut incoming) = inspector {
                if !incoming.network_collected
                    && let Some(prev) = &mut out.inspector
                    && prev.network_collected
                {
                    incoming.network = std::mem::take(&mut prev.network);
                    incoming.network_collected = true;
                }
                out.inspector = Some(incoming);
            }
            let free = MAX_INPUT.saturating_sub(out.opened.len());
            out.opened.extend(opened.into_iter().take(free));
            for (nav_gen, seq, op) in popup_ops {
                let _ = ferrum_js::enqueue_tagged_popup_op(
                    &mut out.popup_ops,
                    nav_gen,
                    seq,
                    op,
                    MAX_INPUT,
                );
            }
            if let Some(video) = video_update {
                out.video = Some(video);
            }
            if let Some(frame) = frame
                && let Some(displaced) = out.frame.replace(frame)
            {
                let (seq, w, h) = (displaced.seq, displaced.w, displaced.h);
                if let Some(pixels) = displaced.into_owned_pixels() {
                    state.spare_meta = (seq, w, h);
                    state.spare = pixels;
                }
            }
            // Never self-wake in a 0 ms loop while `scroll_gesture` is active and
            // `tick_input` deferred a timer: let the host's frame cadence drive
            // smooth-scroll steps cleanly and drain due timers once scrolling settles.
            if tab.deferred_tick_work && !scroll_gesture {
                state.tick = true;
                self.pipe.wake.notify_one();
            }
            interesting
        };
        if should_wake {
            self.pipe.wake_ui();
        }
    }
}

impl Tab {
    pub(crate) fn desktop(
        id: u32,
        url: Url,
        http: HttpClient,
        store: &mut BrowserStorage,
        width: f32,
        height: f32,
        visible: bool,
        ui_wake: Arc<OnceLock<ferrum_platform::WindowWaker>>,
    ) -> Self {
        Self::desktop_with_request(
            id,
            HttpRequest::get(url),
            http,
            store,
            width,
            height,
            visible,
            ui_wake,
            TabPopupInit::default(),
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn desktop_with_request(
        id: u32,
        initial_request: HttpRequest,
        http: HttpClient,
        store: &mut BrowserStorage,
        width: f32,
        height: f32,
        visible: bool,
        ui_wake: Arc<OnceLock<ferrum_platform::WindowWaker>>,
        popup: TabPopupInit,
        session_storage: Option<ferrum_js::StorageNamespace>,
    ) -> Self {
        let url = initial_request.url.clone();
        let mut shell = Self::empty(id, url.clone(), http.clone(), store, width, height);
        // A top-level tab owns its ephemeral base range in the UI process;
        // the same base goes to the renderer document process and threaded
        // renderer, so opaque contexts of the tab never collide with others.
        shell.ensure_ephemeral_base();
        if popup.sandbox.is_some_and(|sb| !sb.allow_same_origin) {
            // Opaque sandbox: isolate this tab's processed-resource cache.
            shell.resource_cache_scope =
                crate::resource_cache::ephemeral_scope_for(shell.ephemeral_scope_base);
        }
        if let Some(session) = session_storage {
            shell.session_storage = session;
        }
        let shared_session = shell.session_storage.clone();
        let initial_blank = (popup.creator_base_url.is_some() || popup.creator_origin.is_some())
            .then(|| BlankCreator {
                base_url: popup.creator_base_url.clone(),
                origin: popup.creator_origin.clone(),
            });
        shell.apply_popup_init(popup.clone());
        let view = View {
            w: width.round().max(1.) as u32,
            h: height.round().max(1.) as u32,
            dark: shell.dark_mode,
            reduced_motion: shell.reduced_motion,
            preserve_net_log: false,
            lang: shell.language,
            visible,
            focused: visible,
            caret: false,
            panel: None,
            gpu_video: false,
        };
        let pipe = Pipe::with_waker(view, ui_wake);
        let mut profile = store.for_tab();
        profile.resource_cache_scope = shell.resource_cache_scope;
        profile.ephemeral_scope_base = shell.ephemeral_scope_base;
        profile.ephemeral_owner = shell.ephemeral_owner();
        let target = url.clone();
        let endpoint = pipe.clone();
        let task = thread::Builder::new()
            .name(format!("Ferrum tab {id}"))
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                // Windows desktop production uses one AppContainer process
                // per document. That path does not use the in-process page
                // cache; its cross-document history always reloads through
                // the host history broker. Address-bar navigation and reload
                // replace the child without dispatching pagehide.
                #[cfg(windows)]
                if process::enabled() {
                    process::start(
                        endpoint,
                        id,
                        target,
                        http,
                        profile,
                        view,
                        popup,
                        shared_session,
                    );
                    return;
                }
                Renderer::start(
                    endpoint,
                    id,
                    target,
                    http,
                    profile,
                    view,
                    popup,
                    shared_session,
                )
            });
        // Keep a failed proxy attached. Otherwise later address-bar
        // navigation on this shell would accidentally run on the UI thread.
        let started = task.is_ok();
        if !started {
            pipe.stop();
            shell.title = shell.language.strings().tab_spawn_failed_title.to_owned();
        }
        shell.worker = Some(Box::new(Client {
            pipe,
            thread: task.ok(),
            retry_width: std::cell::Cell::new(171.),
            frame: None,
            pending_deltas: VecDeque::new(),
            committed_seq: None,
            video_shift_y: 0,
            video: None,
            video_dirty: false,
            pending_dirty_rows: None,
            pointer: None,
            inspector: Inspector::default(),
            height: None,
            top_layer: None,
            matches: 0,
            back: false,
            forward: false,
            back_same_doc: false,
            forward_same_doc: false,
            committed_url: None,
            has_csp: false,
            selected: false,
            pointer_captured: false,
            busy: std::cell::Cell::new(started),
            image_anim_deadline: std::cell::Cell::new(None),
            ack: 0,
            last_tick: std::cell::Cell::new(Instant::now()),
            suppress_fullscreen: 0,
            suppress_console: 0,
            pending_scroll_serial: std::cell::Cell::new(0),
            suppress_network: 0,
            suppress_perf: 0,
            preserve_net_log: false,
            saved_preserved_network: Vec::new(),
            provisional_nav_entry: None,
            inspector_received_at: None,
            pending_doc_net: 0,
            pending_bg_net: 0,
            last_stage_timings: (0, 0, 0, 0, false, 0, 0, 0),
            work_dispatched_at: std::cell::Cell::new(None),
            last_ram_poll: None,
            cached_ram_bytes: (0, 0),
            opened: VecDeque::new(),
            popup_ops: VecDeque::new(),
        }));
        if started {
            shell.send_request_with_blank_creator(initial_request, true, initial_blank, store);
        }
        shell
    }

    pub(crate) fn configure_gpu_video(&mut self, enabled: bool) {
        if let Some(worker) = &self.worker {
            worker.configure(|v| v.gpu_video = enabled);
        } else {
            self.set_gpu_video_overlay_enabled(enabled);
        }
    }
    pub(crate) fn active_video_overlay(
        &self,
        vp: Rect,
    ) -> Option<ferrum_platform::GpuVideoOverlay<'_>> {
        let worker = self.worker.as_ref()?;
        worker.video.as_ref()?.as_gpu_overlay(vp, worker.video_shift_y)
    }

    /// Piggyback only detected losses on a normal renderer turn. No IPC or
    /// acknowledgement is awaited by the native presentation thread.
    pub(crate) fn note_video_submission(&mut self, serial: Option<u64>) {
        let Some(worker) = &mut self.worker else { return };
        let Some(video) = &mut worker.video else { return };
        let Some((previous, current)) = video.submitted(serial) else { return };
        let mut state = worker.pipe.lock();
        if !state.closed && state.view.visible && state.view.gpu_video
            && state.video_gaps.len() < MAX_INPUT
        {
            state.video_gaps.push((self.nav_generation, previous, current));
            state.tick = true;
            worker.pipe.wake.notify_one();
        }
    }

    pub(crate) fn take_video_overlay_dirty(&mut self) -> bool {
        self.worker
            .as_mut()
            .is_some_and(|c| std::mem::take(&mut c.video_dirty))
    }
    pub(crate) fn has_video_overlay_dirty(&self) -> bool {
        self.worker.as_ref().is_some_and(|c| c.video_dirty)
    }
    pub(crate) fn take_frame_dirty_rows(&mut self) -> Option<(u32, u32)> {
        self.worker
            .as_mut()
            .and_then(|c| c.pending_dirty_rows.take())
    }
    pub(crate) fn preserve_presented_viewport(
        &mut self,
        painter: &Painter,
        vp_px: (u32, u32, u32, u32),
        seq: u64,
    ) {
        if let Some(worker) = &mut self.worker {
            worker.preserve_presented_viewport(painter, vp_px, seq);
        }
    }
    pub(crate) fn paint_viewport_damage(
        &mut self,
        painter: &mut Painter,
        fonts: &mut FontSystem,
        vp: Rect,
        caret: bool,
        cached_vp_seq: Option<u64>,
    ) -> ViewportDamageResult {
        if let Some(worker) = &mut self.worker {
            self.viewport_w = vp.width;
            self.viewport_h = vp.height;
            worker.paint_viewport_damage(
                painter,
                fonts,
                vp,
                caret,
                self.dark_mode,
                self.reduced_motion,
                self.language,
                cached_vp_seq,
            )
        } else {
            let vp_x = vp.x.round().max(0.0) as u32;
            let vp_y = vp.y.round().max(0.0) as u32;
            let vp_w = vp.width.round().max(1.0) as u32;
            let vp_h = vp.height.round().max(1.0) as u32;
            if cached_vp_seq.is_none() {
                self.retained_scroll_bufs.clear();
            }
            self.paint(painter, fonts, vp, caret);
            let next_seq = Some(cached_vp_seq.unwrap_or(0).wrapping_add(1).max(1));
            if cached_vp_seq.is_some() && self.last_paint_damage.incremental {
                let gpu_shift = self.last_paint_damage.scroll_shift.map(|mut sh| {
                    sh.rect.x = sh.rect.x.saturating_add(vp_x);
                    sh.rect.y = sh.rect.y.saturating_add(vp_y);
                    sh
                });
                let dirty_boxes = self
                    .last_paint_damage
                    .dirty_spans
                    .iter()
                    .copied()
                    .filter(|&(r0, r1)| r1 > r0)
                    .map(|(r0, r1)| ferrum_platform::PixelBox {
                        x: vp_x,
                        y: vp_y.saturating_add(r0),
                        width: vp_w,
                        height: r1 - r0,
                    })
                    .collect();
                ViewportDamageResult {
                    new_seq: next_seq,
                    gpu_shift,
                    dirty_boxes,
                }
            } else {
                ViewportDamageResult {
                    new_seq: next_seq,
                    gpu_shift: None,
                    dirty_boxes: vec![ferrum_platform::PixelBox {
                        x: vp_x,
                        y: vp_y,
                        width: vp_w,
                        height: vp_h,
                    }],
                }
            }
        }
    }
    pub(crate) fn prepare_panel(
        &mut self,
        visible: bool,
        focused: bool,
        panel: Option<DevToolsTab>,
    ) {
        if let Some(worker) = &self.worker {
            worker.configure(|v| {
                v.visible = visible;
                v.focused = focused;
                v.panel = panel;
            });
        } else {
            self.set_page_activity(visible, focused);
        }
    }
    pub(super) fn set_page_activity(&mut self, visible: bool, focused: bool) {
        let focused = visible && focused;
        if self.page_visible == visible && self.page_focused == focused {
            return;
        }
        if !visible {
            self.leave_pointer();
            self.smooth_scroll.cancel();
        }
        if self.page_visible != visible {
            self.set_image_animations_visible(visible, Instant::now());
        }
        self.page_visible = visible;
        self.page_focused = focused;
        if let Some(js) = &mut self.js {
            js.update_visibility(visible, focused);
        }
        self.propagate_focused_child_activity(visible, focused);
        self.needs_repaint = true;
    }
    /// PID of the active AppContainer process. A threaded embedder has no child.
    #[cfg(windows)]
    pub fn renderer_pid(&self) -> Option<u32> {
        self.worker
            .as_ref()?
            .pipe
            .lock()
            .process
            .as_ref()?
            .upgrade()
            .map(|p| p.id())
    }
    /// Stop only this tab's job. A reload starts a clean renderer.
    #[cfg(windows)]
    pub fn terminate_renderer(&self) -> bool {
        let Some(client) = self.worker.as_ref() else {
            return false;
        };
        let Some(process) = client
            .pipe
            .lock()
            .process
            .as_ref()
            .and_then(|p| p.upgrade())
        else {
            return false;
        };
        process.stop();
        true
    }
    pub(crate) fn is_remote(&self) -> bool {
        self.worker.is_some()
    }
    pub(crate) fn worker_active(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| w.active())
    }
    pub(crate) fn time_until_tick(&self, now: Instant) -> Option<Duration> {
        let Some(client) = self.worker.as_ref() else {
            let mut wait = self
                .next_image_animation_deadline()
                .map(|deadline| deadline.saturating_duration_since(now));
            if let Some(timer_wait) = self.next_js_timer_delay() {
                wait = Some(wait.map_or(timer_wait, |w| w.min(timer_wait)));
            }
            if self.is_loading() || self.has_pending_js_requests() {
                let fast = tick_interval(true, true, self.page_visible);
                wait = Some(wait.map_or(fast, |w| w.min(fast)));
            } else if self.has_fast_active_work() {
                let fast = tick_interval(false, true, self.page_visible);
                wait = Some(wait.map_or(fast, |w| w.min(fast)));
            }
            return wait;
        };
        let state = client.pipe.lock();
        if state.closed {
            return None;
        }
        let mut wait = next_tick_wait(
            self.is_loading() || client.pending_bg_net > 0,
            client.busy.get(),
            state.view.visible,
            client.image_anim_deadline.get(),
            client.last_tick.get(),
            now,
        );
        if state.view.visible {
            if let Some(since) = client.work_dispatched_at.get()
                && client.ack.max(state.output.ack) < state.serial
            {
                let elapsed = now.saturating_duration_since(since);
                if elapsed >= Duration::from_millis(120) {
                    wait = wait.min(Duration::from_millis(100));
                } else {
                    wait = wait.min(Duration::from_millis(120).saturating_sub(elapsed));
                }
            } else if state.view.panel.is_some()
                && (client.pending_doc_net > 0 || client.pending_bg_net > 0)
            {
                wait = wait.min(Duration::from_millis(250));
            }
        }
        Some(wait)
    }
    pub(crate) fn opened_by_page(&mut self) -> VecDeque<(u64, ferrum_js::OpenTabRequest, bool)> {
        if let Some(c) = &mut self.worker {
            return std::mem::take(&mut c.opened);
        }
        self.drain_js_popup_queues(false);
        self.drain_child_popup_queues(false);
        std::mem::take(&mut self.pending_open_tabs)
    }
    pub(crate) fn take_popup_ops(&mut self) -> VecDeque<(u64, u64, ferrum_js::PopupOp)> {
        if let Some(c) = &mut self.worker {
            return std::mem::take(&mut c.popup_ops);
        }
        self.drain_js_popup_queues(false);
        self.drain_child_popup_queues(false);
        std::mem::take(&mut self.pending_popup_ops)
    }
    pub(crate) fn page_cursor(&self, x: f32, y: f32) -> Option<CursorIcon> {
        self.worker.as_ref()?.pointer(x, y)
    }
    pub(crate) fn content_policy(&self) -> bool {
        self.worker
            .as_ref()
            .map_or(self.csp.is_some(), |c| c.has_csp)
    }
    pub fn has_selection(&self) -> bool {
        self.worker
            .as_ref()
            .map_or(!self.selected_text_str().is_empty(), |c| c.selected)
    }
    pub(crate) fn page_height(&self) -> Option<f32> {
        if let Some(c) = &self.worker {
            c.height
        } else {
            self.layout.as_ref().map(|l| l.content_height)
        }
    }
    pub(crate) fn find_count(&self) -> usize {
        self.worker
            .as_ref()
            .map_or(self.search_matches.len(), |c| c.matches)
    }
    pub(crate) fn reset_find(&mut self) {
        if let Some(c) = &mut self.worker {
            c.matches = 0;
            c.post(Command::ResetFind);
        }
        self.search_matches.clear();
        self.active_match = None;
        self.needs_repaint = true;
    }
    pub(crate) fn inspect(&mut self, node: Option<NodeId>) {
        if let Some(c) = &self.worker {
            let version = self.nav_generation;
            c.post(Command::Inspect(version, node.map(|id| id.0)));
        }
        self.inspected_node = node;
        self.needs_repaint = true;
    }
    pub(crate) fn set_scroll_position(&mut self, y: f32) {
        self.smooth_scroll.cancel();
        let max_sy = self.max_scroll_y();
        let snapped = if max_sy > 0.0 && (y - max_sy).abs() <= 0.5 {
            max_sy
        } else if y <= 0.5 {
            0.0
        } else {
            y.round()
        };
        if let Some(c) = &self.worker {
            c.send(Input::Scroll(snapped));
        }
        let old_y = self.scroll_y;
        self.scroll_y = snapped.clamp(0., max_sy);
        let moved = (self.scroll_y - old_y).abs() > 0.1;
        if moved || self.worker.is_some() {
            self.note_active_scroll_gesture(Duration::from_millis(120));
            self.video_only_nodes.clear();
            self.needs_repaint = true;
        }
        if moved && let Some(js) = &mut self.js {
            js.scroll_pos = (self.scroll_x / self.zoom, self.scroll_y / self.zoom);
            view::notify(js, None);
        }
    }
    pub(crate) fn fullscreen_element(&self) -> Option<NodeId> {
        if let Some(c) = &self.worker {
            c.top_layer
        } else {
            self.js.as_ref()?.fullscreen_element()
        }
    }
    pub(crate) fn leave_fullscreen(&mut self) {
        if let Some(c) = &mut self.worker {
            c.leave();
        }
        if let Some(js) = &mut self.js {
            js.leave_fullscreen();
        }
        self.needs_repaint = true;
    }
    pub(crate) fn fullscreen_layout(&mut self) {
        self.needs_style_and_layout = true;
        self.needs_repaint = true;
        if let Some(c) = &self.worker {
            let restore = self.restore_scroll.take();
            let (x, y) = (self.scroll_x, self.scroll_y);
            c.post(Command::Reflow(restore, x, y));
        }
    }
    pub(crate) fn change_theme(&mut self, dark: bool) {
        if let Some(c) = &self.worker {
            c.configure(|v| v.dark = dark);
        }
        if self.dark_mode == dark {
            return;
        }
        if self.worker.is_some() {
            // The worker owns layout and media-query discovery for this tab;
            // record the theme and drop any host-side scan keys so a later
            // in-process pass (if the worker goes away) cannot reuse them.
            self.dark_mode = dark;
            self.reset_scan_caches();
            return;
        }
        // In-process tabs follow the same invalidation as `set_dark_mode`:
        // media-query driven `<picture><source media>` / `<link media>`
        // discovery must rerun and child frames must follow the theme.
        self.set_dark_mode(dark);
    }
    pub(crate) fn change_reduced_motion(&mut self, reduced: bool) {
        if let Some(c) = &self.worker {
            c.configure(|v| v.reduced_motion = reduced);
        }
        self.set_reduced_motion(reduced);
    }
    pub(crate) fn change_language(&mut self, lang: crate::i18n::Language) {
        if let Some(c) = &self.worker {
            c.configure(|v| v.lang = lang);
        }
        self.set_language(lang);
        if self.is_crashed() {
            self.title = lang.strings().tab_crashed_title.to_owned();
            self.needs_repaint = true;
        }
    }
    pub(crate) fn is_crashed(&self) -> bool {
        self.worker.as_ref().is_some_and(|c| c.thread.is_none())
    }
    pub(super) fn poll_worker(&mut self) -> TabAction {
        let mut worker = self.worker.take().expect("desktop tab");
        let result = worker.receive(self);
        self.worker = Some(worker);
        result
    }
    pub(super) fn remote_request(
        &mut self,
        req: HttpRequest,
        push: bool,
        blank_creator: Option<BlankCreator>,
        storage: &mut BrowserStorage,
    ) {
        if self.worker.as_ref().is_some_and(|c| c.thread.is_none()) {
            let ui_wake = self
                .worker
                .as_ref()
                .map(|c| Arc::clone(&c.pipe.ui_wake))
                .unwrap_or_default();
            let mut restart = Self::desktop_with_request(
                self.id,
                req,
                self.http.clone(),
                storage,
                self.viewport_w,
                self.viewport_h,
                true,
                ui_wake,
                TabPopupInit {
                    opener: self.opener,
                    window_name: self.window_name.clone(),
                    sandbox: self.popup_sandbox,
                    host_named_windows: self.last_synced_host_names.clone(),
                    creator_base_url: self.creator_base_url.clone(),
                    creator_origin: self.creator_origin.clone(),
                },
                Some(self.session_storage.clone()),
            );
            restart.popup_aliases = self.popup_aliases.clone();
            restart.popup_alias_origins = self.popup_alias_origins.clone();
            restart.named_opener = self.named_opener;
            restart.opened_by_script = self.opened_by_script;
            restart.browsing_group_id = self.browsing_group_id;
            restart.opener_origin = self.opener_origin.clone();
            *self = restart;
            return;
        }
        let c = self.worker.as_mut().unwrap();
        if retains_document(c.committed_url.as_ref(), &req, push) {
            c.post(Command::Navigate(Box::new(req), push, blank_creator));
            return;
        }
        // Never show a previous origin's frame or TLS badge under the
        // pending address. The new status and its pixels commit together.
        c.frame = None;
        c.pending_deltas.clear();
        c.committed_seq = None;
        c.video = None;
        c.video_dirty = false;
        c.pending_dirty_rows = None;
        self.favicon = None;
        self.tls_info = None;
        self.http_version = None;
        self.loaded_from_cache = false;
        self.hovered_link = None;
        c.has_csp = false;
        c.pointer_captured = false;
        self.url = req.url.clone();
        self.title = self.language.strings().tab_loading_generic.to_owned();
        self.pending_requests = 1;
        self.needs_repaint = true;
        c.navigate(Command::Navigate(Box::new(req), push, blank_creator));
    }
    pub(crate) fn stop_renderer(&mut self) -> Option<JoinHandle<()>> {
        let c = self.worker.as_mut()?;
        c.pipe.stop();
        c.thread.take()
    }
}

/// Shared predicate deciding whether a browser-initiated `Command::Navigate`
/// stays inside the currently committed document (`javascript:` or `#fragment` jump)
/// rather than replacing the renderer process.
pub(super) fn retains_document(old: Option<&Url>, req: &HttpRequest, push: bool) -> bool {
    if req.url.scheme == "javascript" {
        return true;
    }
    let Some(old) = old else {
        return false;
    };
    if req.bypass_cache
        || req.method != "GET"
        || (old.fragment.is_none() && req.url.fragment.is_none())
        || (!push && old == &req.url)
    {
        return false;
    }
    let mut candidate = old.clone();
    candidate.fragment = req.url.fragment.clone();
    candidate == req.url
}

#[cfg(test)]
mod frame_present_tests {
    use super::*;

    fn scroll_view() -> View {
        View {
            w: 400, h: 240, dark: false, reduced_motion: false,
            preserve_net_log: false, lang: crate::i18n::Language::En,
            caret: false, visible: true, focused: true, panel: None, gpu_video: false,
        }
    }

    #[test]
    fn wheel_crossing_service_deadline_publishes_before_timer() {
        let view = scroll_view();
        let pipe = Pipe::new(view);
        let url = Url::parse("about:blank").unwrap();
        let mut renderer = Renderer::new(
            pipe.clone(), 1, url.clone(), HttpClient::new(), BrowserStorage::in_memory(),
            view, false, TabPopupInit::default(), None,
        );
        renderer.tab.install_html_document(url,
            "<!doctype html><body style='height:5000px'>scroll</body>".into(),
            None, None, &mut renderer.store);
        renderer.tab.tick(&mut renderer.store);
        renderer.tab.ensure_layout(&mut renderer.fonts);
        renderer.tab.js.as_mut().unwrap().eval_script(
            "window.ran = 0; setTimeout(() => window.ran++, 0)").unwrap();
        renderer.last = Some(view);
        let now = Instant::now();
        renderer.last_scroll_input = Some(now);
        renderer.last_scroll_service = Some(now - Duration::from_millis(60));
        let vp = Rect { x: 0., y: 0., width: 400., height: 240. };
        let version = pipe.interrupt.version();
        renderer.render(Work {
            view, version, serial: 3, video_gaps: Vec::new(), force_full_paint: false,
            input: VecDeque::from([Input::Wheel(vp, 100., 100., 0., 120., Modifiers::default())]),
        });
        let ran = |renderer: &mut Renderer| {
            renderer.tab.js.as_mut().unwrap().eval_script("window.ran").unwrap().to_number()
        };
        assert!(renderer.tab.scroll_y > 0.);
        assert_eq!(ran(&mut renderer), 0.);
        {
            let mut state = pipe.lock();
            assert!(state.output.frame.is_some());
            assert!(state.tick);
            assert_eq!(state.output.ack, 3);
            state.serial = 4;
            state.enqueue(Input::Wheel(vp, 100., 100., 0., 60., Modifiers::default()));
            pipe.interrupt.request_yield();
        }
        let service = pipe.work().unwrap();
        assert!(service.input.is_empty());
        assert_eq!(service.serial, 3);
        assert!(pipe.motion_input_pending());
        pipe.interrupt.run(version, || renderer.render(service));
        assert_eq!(ran(&mut renderer), 1.);
        assert_eq!(pipe.lock().output.ack, 3);
        assert_eq!(pipe.work().unwrap().serial, 4);
        assert!(!pipe.motion_input_pending());
    }

    #[test]
    fn post_wheel_service_does_not_consume_or_ack_later_input() {
        let view = scroll_view();
        let vp = Rect { x: 0., y: 0., width: 400., height: 240. };
        for discrete in [false, true] {
            let pipe = Pipe::new(view);
            {
                let mut state = pipe.lock();
                state.after_wheel = Some((view, pipe.interrupt.version(), 5));
                state.serial = 6;
                state.tick = true;
                state.enqueue(Input::Wheel(vp, 120., 120., 0., 40., Modifiers::default()));
                if discrete { state.enqueue(Input::Task(Command::Char('x'))); }
            }
            pipe.interrupt.request_yield();
            let work = pipe.work().unwrap();
            if discrete {
                assert_eq!(work.serial, 6);
                assert_eq!(work.input.len(), 2);
            } else {
                assert_eq!(work.serial, 5);
                assert!(work.input.is_empty());
                assert_eq!(pipe.lock().input.len(), 1);
                assert!(pipe.motion_input_pending());
                assert!(!pipe.interrupt.is_yield_requested());
                pipe.interrupt.run(work.version, || {
                    assert!(!Interrupt::yield_requested());
                    pipe.interrupt.request_yield();
                    assert!(Interrupt::yield_requested());
                });
                let next = pipe.work().unwrap();
                assert_eq!(next.serial, 6);
                assert_eq!(next.input.len(), 1);
            }
            assert!(!pipe.interrupt.is_yield_requested());
            assert!(!pipe.motion_input_pending());
        }
    }

    #[test]
    fn clicks_and_keyboard_request_a_safe_yield_but_hover_does_not() {
        let vp = Rect { x: 0., y: 0., width: 640., height: 480. };
        let mods = Modifiers::default();
        assert!(Input::Task(Command::MouseDown(vp, MouseButton::Left, 4., 6., mods)).requests_yield());
        assert!(Input::Task(Command::MouseUp(vp, MouseButton::Left, 4., 6., mods, None)).requests_yield());
        assert!(Input::Task(Command::KeyDown(Key::Enter, "Enter".into(), 13, mods, false)).requests_yield());
        assert!(Input::Task(Command::Char('a')).requests_yield());
        assert!(Input::Wheel(vp, 4., 6., 0., 100., mods).requests_yield());
        assert!(!Input::Move(vp, 4., 6., mods).requests_yield());
        assert!(!Input::Task(Command::ClearNetLog).requests_yield());
    }

    #[test]
    fn early_input_wakeups_do_not_miss_the_next_animation_deadline() {
        let start = Instant::now();
        let period = tick_interval(false, true, true);
        let early = start + period.mul_f64(0.84);
        assert_eq!(advance_tick(start, early, period), None);
        let remaining = period.saturating_sub(early.duration_since(start));
        assert!(remaining > Duration::ZERO && remaining < period);
        let late = start + period + Duration::from_micros(410);
        assert_eq!(advance_tick(start, late, period), Some(start + period));
        let stalled = start + Duration::from_millis(240);
        assert_eq!(advance_tick(start, stalled, period), Some(stalled));
        assert!(tick_interval(false, false, true) >= Duration::from_millis(100));
        assert!(tick_interval(false, true, false) > period);
    }

    #[test]
    fn image_animation_deadline_schedules_exact_wakeup_without_60hz_spin() {
        let now = Instant::now();
        let last_tick = now;
        // 200ms animated image frame on an otherwise idle visible tab waits the full 200ms
        // rather than spinning at 60 FPS (16.67ms).
        let wait_200 = next_tick_wait(
            false,
            true,
            true,
            Some((now + Duration::from_millis(200), false)),
            last_tick,
            now,
        );
        assert_eq!(wait_200, Duration::from_millis(200));

        // 150ms later, only 50ms remains until the frame boundary.
        let wait_50 = next_tick_wait(
            false,
            true,
            true,
            Some((now + Duration::from_millis(200), false)),
            last_tick,
            now + Duration::from_millis(150),
        );
        assert_eq!(wait_50, Duration::from_millis(50));

        // Fast 30ms animated image frame wakes ahead of the 100ms idle poll.
        let wait_30 = next_tick_wait(
            false,
            true,
            true,
            Some((now + Duration::from_millis(30), false)),
            last_tick,
            now,
        );
        assert_eq!(wait_30, Duration::from_millis(30));

        // Once the deadline tick is dispatched and waiting for Status, avoids 0ms busy-spin.
        let wait_dispatched = next_tick_wait(
            false,
            true,
            true,
            Some((now, true)),
            now,
            now,
        );
        assert_eq!(wait_dispatched, Duration::from_millis(100));

        // Fast JS/CSS animations (image_anim_deadline == None) keep 60 FPS cadence.
        let wait_60hz = next_tick_wait(false, true, true, None, last_tick, now);
        assert_eq!(wait_60hz, tick_interval(false, true, true));
    }

    #[test]
    fn frame_present_anchors_top_left_without_black_top_gap_on_devtools_resize() {
        let (old_w, old_h) = (200u32, 120u32);
        let mut pixels = vec![0u32; (old_w * old_h) as usize];
        for y in 0..old_h {
            for x in 0..old_w {
                pixels[(y * old_w + x) as usize] = 0xFF00_0000 | (y << 8) | (x & 0xFF);
            }
        }
        let frame = Frame::from_owned(old_w, old_h, pixels, 1);

        // 1. Narrowing viewport (opening DevTools): top-left 1:1 with zero top/bottom black gap.
        let mut dst = Painter::new(220, 160);
        dst.clear([0, 0, 0, 255]);
        let narrow = Rect {
            x: 0.0,
            y: 30.0,
            width: 130.0,
            height: 120.0,
        };
        assert!(frame.present(&mut dst, narrow));
        assert_eq!(dst.pixels[30 * 220], 0xFF00_0000);
        assert_eq!(dst.pixels[30 * 220 + 129], 0xFF00_0081);
        assert_eq!(dst.pixels[149 * 220 + 129], 0xFF00_7781);
        // Pixels outside narrow viewport remain untouched (DevTools region).
        assert_eq!(dst.pixels[30 * 220 + 130], 0xFF00_0000);

        // 2. Widening viewport (closing DevTools): top-left 1:1, right strip extends edge pixel.
        let mut dst2 = Painter::new(260, 160);
        dst2.clear([0, 0, 0, 255]);
        let wide = Rect {
            x: 0.0,
            y: 20.0,
            width: 240.0,
            height: 120.0,
        };
        assert!(frame.present(&mut dst2, wide));
        assert_eq!(dst2.pixels[20 * 260 + 199], 0xFF00_00C7);
        assert_eq!(dst2.pixels[20 * 260 + 239], 0xFF00_00C7);
    }

    fn video_layer(serial: u64) -> VideoLayer {
        let nv12 = ferrum_platform::Nv12Frame {
            width: 64,
            height: 32,
            stride_y: 64,
            stride_uv: 64,
            uv_offset: 64 * 32,
            bt709: true,
            full_range: false,
            serial,
            data: Arc::from(vec![128u8; 64 * 48]),
        };
        VideoLayer {
            dst_rect: Rect {
                x: -50.0,
                y: -40.0,
                width: 900.0,
                height: 600.0,
            },
            clip_rect: Rect {
                x: -20.0,
                y: -30.0,
                width: 900.0,
                height: 600.0,
            },
            planes: VideoPlanes::Owned(nv12),
        }
    }

    #[test]
    fn gpu_texture_identity_is_stable_per_picture_and_distinct_across_renderers() {
        let vp = Rect { x: 0., y: 32., width: 640., height: 360. };
        let serial = |v: &PresentedVideo| v.as_gpu_overlay(vp, 0).unwrap().serial;
        let local = 1u64 << 40;
        let mut a = PresentedVideo::receive(video_layer(local | 1), None);
        let b = PresentedVideo::receive(video_layer(local | 1), None);
        let first = serial(&a);
        assert_ne!(first, serial(&b));
        assert_eq!(first, serial(&a));
        a = PresentedVideo::receive(video_layer(local | 1), Some(&mut a));
        assert_eq!(first, serial(&a));
        a = PresentedVideo::receive(video_layer(local | 2), Some(&mut a));
        assert_eq!(first + 1, serial(&a));
        a = PresentedVideo::receive(video_layer(local | 1), Some(&mut a));
        assert_eq!(first + 1, serial(&a));
        a = PresentedVideo::receive(video_layer((2 << 40) | 1), Some(&mut a));
        assert_ne!(first, serial(&a));
        assert_ne!(serial(&b), serial(&a));
    }

    #[test]
    fn video_feedback_ignores_repaints_visibility_changes_and_new_streams() {
        let player = 7u64 << 40;
        let mut video = PresentedVideo::receive(video_layer(player | 1), None);
        let submit = |video: &mut PresentedVideo| video.submitted(Some(video.display_serial()));
        assert_eq!(submit(&mut video), None);
        assert_eq!(submit(&mut video), None);
        video = PresentedVideo::receive(video_layer(player | 4), Some(&mut video));
        assert_eq!(submit(&mut video), Some((player | 1, player | 4)));
        video = PresentedVideo::receive(video_layer(player | 2), Some(&mut video));
        assert_eq!(submit(&mut video), None, "stale UI repaint");
        video.suspend();
        assert_eq!(submit(&mut video), None);
        video = PresentedVideo::receive(video_layer(player | 130), Some(&mut video));
        assert_eq!(submit(&mut video), None, "background playback");
        video = PresentedVideo::receive(video_layer(player | 132), Some(&mut video));
        assert_eq!(submit(&mut video), Some((player | 130, player | 132)));
        assert_eq!(video.submitted(None), None, "CPU fallback");
        video = PresentedVideo::receive(video_layer(player | 200), Some(&mut video));
        assert_eq!(submit(&mut video), None);
        let mut switched = video_layer(player | 201);
        match &mut switched.planes {
            VideoPlanes::Owned(frame) => frame.width = 32,
            #[cfg(windows)]
            VideoPlanes::Shm { .. } => unreachable!(),
        }
        video = PresentedVideo::receive(switched, Some(&mut video));
        assert_eq!(submit(&mut video), None, "seamless ABR switch");
        video = PresentedVideo::receive(video_layer(player | 251), Some(&mut video));
        assert_eq!(
            submit(&mut video),
            Some((player | 201, player | 251)),
            "the 49 missing submissions span a resolution change"
        );
        video = PresentedVideo::receive(video_layer((9 << 40) | 500), Some(&mut video));
        assert_eq!(submit(&mut video), None, "different player");
    }

    #[test]
    #[cfg(windows)]
    fn video_submission_gaps_travel_with_their_document_generation() {
        use ferrum_platform::ipc::Wire;
        let work = Work {
            version: 11,
            serial: 56,
            force_full_paint: false,
            input: VecDeque::new(),
            video_gaps: vec![(7, (1 << 40) | 10, (1 << 40) | 13)],
            view: View {
                w: 640, h: 480, visible: true, focused: true,
                dark: false, reduced_motion: true, preserve_net_log: false, lang: crate::i18n::Language::En, caret: false, panel: None, gpu_video: true,
            },
        };
        let decoded = Work::decode(&work.encode().unwrap()).unwrap();
        assert_eq!(decoded.version, work.version);
        assert_eq!(decoded.video_gaps, work.video_gaps);
        assert_eq!(decoded.view.reduced_motion, work.view.reduced_motion);
    }

    #[test]
    fn a_slow_page_paint_cannot_rewind_video_but_can_move_or_replace_it() {
        let player = 3u64 << 40;
        let mut shown = video_layer(player | 42);
        let mut paint = video_layer(player | 40);
        paint.dst_rect.y = 128.;
        paint.keep_newest_picture(&mut shown);
        assert_eq!(paint.serial(), player | 42);
        assert_eq!(paint.dst_rect.y, 128.);
        assert_eq!(shown.serial(), player | 40);

        // A backward seek still has a newer serial. A new source has a
        // distinct player prefix and may start with a lower serial.
        let mut seek = video_layer(player | 43);
        seek.keep_newest_picture(&mut paint);
        assert_eq!(seek.serial(), player | 43);
        let mut replacement = video_layer((1 << 40) | 1);
        replacement.keep_newest_picture(&mut seek);
        assert_eq!(replacement.serial(), (1 << 40) | 1);
    }

    #[test]
    #[cfg(windows)]
    fn merging_page_and_direct_video_updates_releases_each_displaced_layer() {
        let tab = Tab::empty(
            1,
            Url::parse("about:blank").unwrap(),
            HttpClient::new(),
            &BrowserStorage::in_memory(),
            640.,
            360.,
        );
        let player = 2u64 << 40;
        let update = |generation: u64, frame: Option<u64>| {
            let mut status = Status::new(&tab);
            status.generation = generation;
            Output {
                status: Some(status),
                video: Some(frame.map(|n| video_layer(player | n))),
                ..Output::default()
            }
        };
        let mut pending = update(1, Some(8));
        let (_, displaced) = pending.merge(update(1, Some(5)));
        assert_eq!(displaced.flatten().unwrap().serial(), player | 5);
        let (_, displaced) = pending.merge(update(2, Some(1)));
        assert_eq!(displaced.flatten().unwrap().serial(), player | 8);
        let (_, displaced) = pending.merge(update(2, None));
        assert_eq!(displaced.flatten().unwrap().serial(), player | 1);
        assert!(matches!(pending.video, Some(None)));
    }

    #[test]
    fn video_scroll_preview_translates_clip_and_keeps_texture_identity() {
        let vp = Rect { x: 10., y: 90., width: 640., height: 360. };
        let mut layer = video_layer(17);
        layer.dst_rect = Rect { x: 20., y: 25., width: 320., height: 180. };
        layer.clip_rect = layer.dst_rect;
        let initial = layer.as_gpu_overlay(vp, 0).unwrap();
        let moved = layer.as_gpu_overlay(vp, -55).unwrap();
        assert_eq!(moved.serial, initial.serial);
        assert_eq!(moved.dst_rect.y, initial.dst_rect.y - 55.);
        assert_eq!(moved.clip_rect.y, vp.y);
        assert_eq!(moved.clip_rect.height, 150.);
        assert!(layer.as_gpu_overlay(vp, -240).is_none());
        assert_eq!(layer.as_gpu_overlay(vp, 0).unwrap().dst_rect.y, initial.dst_rect.y);
    }

    #[test]
    fn video_overlay_clip_cannot_escape_webpage_viewport() {
        let layer = video_layer(7);
        let vp = Rect {
            x: 0.0,
            y: 80.0,
            width: 400.0,
            height: 300.0,
        };
        let gpu = layer.as_gpu_overlay(vp, 0).expect("visible overlap");
        assert!(gpu.clip_rect.x >= vp.x);
        assert!(gpu.clip_rect.y >= vp.y);
        assert!(gpu.clip_rect.x + gpu.clip_rect.width <= vp.x + vp.width + 0.01);
        assert!(gpu.clip_rect.y + gpu.clip_rect.height <= vp.y + vp.height + 0.01);
        assert_eq!(gpu.serial, 7);
    }

    #[test]
    fn tab_net_waker_wakes_on_js_fetch_and_time_until_tick_avoids_idle_stall() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                std::thread::sleep(Duration::from_millis(30));
                let body = "spa-ok";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let base = Url::parse(&format!("http://{addr}/")).unwrap();
        let mut storage = BrowserStorage::in_memory();
        let mut tab = Tab::empty(1, base.clone(), HttpClient::new(), &storage, 800., 600.);
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_clone = Arc::clone(&wakes);
        tab.set_net_waker(Arc::new(move || {
            wakes_clone.fetch_add(1, Ordering::SeqCst);
        }));
        tab.install_html_document(
            base,
            "<!doctype html><head><link rel='icon' href='data:,'></head><body></body>".into(),
            None,
            None,
            &mut storage,
        );
        tab.stop_loading();
        tab.tick(&mut storage);

        // 1. Genuinely idle non-worker tab sleeps cleanly (no active fast work, no tick wait).
        assert!(!tab.is_loading());
        assert!(!tab.has_fast_active_work());
        assert_eq!(tab.time_until_tick(Instant::now()), None);

        // 2. Loading non-worker tab must not wait 100ms per hop.
        tab.pending_requests = 1;
        assert!(tab.is_loading());
        assert!(tab.has_fast_active_work());
        assert_eq!(
            tab.time_until_tick(Instant::now()),
            Some(Duration::from_millis(12))
        );
        tab.pending_requests = 0;

        // 3. Far-future timer does not spin at 60Hz; imminent timer activates fast ticking.
        tab.js
            .as_mut()
            .unwrap()
            .eval_script("var farId = setTimeout(function(){}, 5000);")
            .unwrap();
        assert!(!tab.has_fast_active_work());
        let far_wait = tab.time_until_tick(Instant::now()).expect("far timer wait");
        assert!(far_wait > Duration::from_secs(1));

        tab.js
            .as_mut()
            .unwrap()
            .eval_script("var nearId = setTimeout(function(){}, 20);")
            .unwrap();
        assert!(tab.has_fast_active_work());
        let near_wait = tab.time_until_tick(Instant::now()).expect("near timer wait");
        assert!(near_wait <= Duration::from_millis(20));
        tab.js
            .as_mut()
            .unwrap()
            .eval_script("clearTimeout(farId); clearTimeout(nearId);")
            .unwrap();
        assert!(!tab.has_fast_active_work());
        assert_eq!(tab.time_until_tick(Instant::now()), None);

        // 4. Pending JS fetch() activates fast work, lowers time_until_tick, and fires net_waker.
        wakes.store(0, Ordering::SeqCst);
        tab.js
            .as_mut()
            .unwrap()
            .eval_script("var spaRes = ''; fetch('/api').then(r => r.text()).then(t => { spaRes = t; });")
            .unwrap();
        assert!(tab.has_pending_js_requests());
        assert!(tab.has_fast_active_work());
        assert_eq!(
            tab.time_until_tick(Instant::now()),
            Some(Duration::from_millis(12))
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        while wakes.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            wakes.load(Ordering::SeqCst) > 0,
            "Tab net_waker must fire immediately when background JS fetch() completes"
        );
        while tab.has_pending_js_requests() && Instant::now() < deadline {
            tab.tick(&mut storage);
            std::thread::sleep(Duration::from_millis(2));
        }
        let val = tab.js.as_mut().unwrap().eval_script("spaRes").unwrap();
        assert_eq!(tab.js.as_mut().unwrap().val_to_string(&val), "spa-ok");
        assert!(!tab.has_fast_active_work());
        assert_eq!(tab.time_until_tick(Instant::now()), None);

        srv.join().unwrap();
    }

    #[test]
    fn paint_viewport_damage_coalesces_partial_deltas_preserving_stationary_fixed_bars() {
        use ferrum_platform::{GpuScrollShift, PixelBox, PlatformWindow, WindowConfig};

        let (win_w, win_h) = (320u32, 260u32);
        let vp = Rect {
            x: 0.0,
            y: 40.0,
            width: 300.0,
            height: 220.0,
        };
        let (vp_w, vp_h) = (300u32, 220u32);

        let make_partial_delta = |seq: u64,
                                  base_seq: u64,
                                  scroll_shift: Option<GpuScrollShift>,
                                  spans: &[(u32, u32)],
                                  paint_row: &dyn Fn(u32, u32) -> u32|
         -> Frame {
            // Fill non-dirty rows with sentinel poison bytes to guarantee `apply_incremental`
            // and `present_damage` never read outside `dirty_spans`!
            let mut buf = vec![0xDEAD_BEEFu32; (vp_w * vp_h) as usize];
            let mut dy0 = vp_h;
            let mut dy1 = 0u32;
            for &(r0, r1) in spans {
                dy0 = dy0.min(r0);
                dy1 = dy1.max(r1);
                for r in r0..r1 {
                    for x in 0..vp_w {
                        buf[(r * vp_w + x) as usize] = paint_row(x, r);
                    }
                }
            }
            Frame {
                pixels: FramePixels::Owned(buf),
                w: vp_w,
                h: vp_h,
                seq,
                base_seq,
                partial_only: true,
                video_shift_y: 0,
                scroll_shift,
                dirty_spans: spans.to_vec(),
                dirty_y0: dy0.min(dy1),
                dirty_y1: dy1,
            }
        };

        let mut storage = BrowserStorage::in_memory();
        let mut tab = Tab::desktop(
            1,
            Url::parse("about:blank").unwrap(),
            HttpClient::new(),
            &mut storage,
            vp_w as f32,
            vp_h as f32,
            false,
            Arc::default(),
        );
        let mut fonts = FontSystem::new();

        // --- Sub-case A: `!full_w` (fixed topbar `0..36` + fixed left sidebar `x: 0..64, y: 36..220`) ---
        // Coalesces 3 `partial_only` deltas in one UI present:
        //   Delta 1 (`1 -> 2`): no scroll, mutates fixed topbar (`6..18`), fixed left sidebar (`80..100`),
        //                       and scrollable content (`130..146`).
        //   Delta 2 (`2 -> 3`): scrolls `x: 64..300, y: 36..220` down by `+24 px` + mutates topbar (`20..30`)
        //                       + newly exposed bottom strip (`196..220`).
        //   Delta 3 (`3 -> 4`): scrolls `x: 64..300, y: 36..220` down by `+16 px`
        //                       + newly exposed bottom strip (`204..220`).
        let mut dst = Painter::new(win_w, win_h);
        for y in 0..win_h {
            for x in 0..win_w {
                dst.pixels[(y * win_w + x) as usize] = 0xFF10_0000 | (y << 8) | x;
            }
        }
        let mut win = PlatformWindow::new_headless(WindowConfig {
            width: win_w,
            height: win_h,
            ..Default::default()
        });
        win.present(&dst.pixels, win_w, win_h);

        let sub_rect_sidebar = PixelBox {
            x: 64,
            y: 36,
            width: vp_w - 64,
            height: vp_h - 36,
        };
        // Snapshot the post-Delta-0 viewport so Delta 1/2/3 row generators keep untouched columns exact.
        let base_vp_px = |x: u32, r: u32| -> u32 { 0xFF10_0000 | ((r + 40) << 8) | x };
        let d1 = make_partial_delta(
            2,
            1,
            None,
            &[(6, 18), (80, 100), (130, 146)],
            &|x, r| {
                if r < 18 {
                    0xFFA1_0000 | (r << 8) | x
                } else if r < 100 {
                    if x < 64 {
                        0xFFB2_0000 | (r << 8) | x
                    } else {
                        base_vp_px(x, r)
                    }
                } else if x >= 64 {
                    0xFFC3_0000 | (r << 8) | x
                } else {
                    base_vp_px(x, r)
                }
            },
        );
        let d2 = make_partial_delta(
            3,
            2,
            Some(GpuScrollShift {
                rect: sub_rect_sidebar,
                dy: 24,
            }),
            &[(20, 30), (196, 220)],
            &|x, r| {
                if r < 30 {
                    0xFFD4_0000 | (r << 8) | x
                } else if x < 64 {
                    base_vp_px(x, r)
                } else {
                    0xFFE5_0000 | (r << 8) | x
                }
            },
        );
        let d3 = make_partial_delta(
            4,
            3,
            Some(GpuScrollShift {
                rect: sub_rect_sidebar,
                dy: 16,
            }),
            &[(204, 220)],
            &|x, r| {
                if x < 64 {
                    base_vp_px(x, r)
                } else {
                    0xFFF6_0000 | (r << 8) | x
                }
            },
        );

        {
            let client = tab.worker.as_mut().expect("worker client");
            client.frame = None;
            client.pending_deltas.clear();
            client.committed_seq = Some(1);
            client.pending_deltas.push_back(d1);
            client.pending_deltas.push_back(d2);
            client.pending_deltas.push_back(d3);

            let res = client.paint_viewport_damage(
                &mut dst,
                &mut fonts,
                vp,
                false,
                true,
                false,
                crate::i18n::Language::En,
                Some(1),
            );
            assert_eq!(res.new_seq, Some(4));
            assert_eq!(
                res.gpu_shift,
                Some(GpuScrollShift {
                    rect: PixelBox {
                        x: 64,
                        y: 40 + 36,
                        width: vp_w - 64,
                        height: vp_h - 36,
                    },
                    dy: 40,
                }),
                "coalesced partial deltas must preserve combined GpuScrollShift without full-upload fallback"
            );
            win.present_damage(&dst.pixels, win_w, win_h, res.gpu_shift, &res.dirty_boxes, None);
        }
        let PlatformWindow::Headless(hw) = &win else {
            panic!("expected HeadlessWindow");
        };
        assert_eq!(
            hw.framebuffer, dst.pixels,
            "!full_w (fixed topbar + left sidebar) multi-delta coalescing must keep GPU backbuffer 100% identical to CPU painter"
        );

        // --- Sub-case B: `full_w` (fixed topbar `0..32` + fixed footer `192..220`, scrollable `32..192`) ---
        // Delta 1 (`4 -> 5`): scrolls `+28 px` AND mutates fixed topbar (`4..16`), boundary-straddling
        //                     rows (`26..44`), scrollable content (`110..124`), and fixed footer (`198..214`).
        // Delta 2 (`5 -> 6`): scrolls `+20 px` + newly exposed strip (`172..192`).
        let sub_rect_full_w = PixelBox {
            x: 0,
            y: 32,
            width: vp_w,
            height: 160,
        };
        let b1 = make_partial_delta(
            5,
            4,
            Some(GpuScrollShift {
                rect: sub_rect_full_w,
                dy: 28,
            }),
            &[(4, 16), (26, 44), (110, 124), (164, 192), (198, 214)],
            &|x, r| 0xFF55_0000 | (r << 8) | x,
        );
        let b2 = make_partial_delta(
            6,
            5,
            Some(GpuScrollShift {
                rect: sub_rect_full_w,
                dy: 20,
            }),
            &[(172, 192)],
            &|x, r| 0xFF77_0000 | (r << 8) | x,
        );
        {
            let client = tab.worker.as_mut().expect("worker client");
            client.pending_deltas.push_back(b1);
            client.pending_deltas.push_back(b2);
            let res = client.paint_viewport_damage(
                &mut dst,
                &mut fonts,
                vp,
                false,
                true,
                false,
                crate::i18n::Language::En,
                Some(4),
            );
            assert_eq!(res.new_seq, Some(6));
            assert_eq!(
                res.gpu_shift,
                Some(GpuScrollShift {
                    rect: PixelBox {
                        x: 0,
                        y: 40 + 32,
                        width: vp_w,
                        height: 160,
                    },
                    dy: 48,
                })
            );
            let uploaded_rows: u32 = res.dirty_boxes.iter().map(|b| b.height).sum();
            assert!(
                uploaded_rows < vp_h,
                "full_w coalescing must upload only dirty+stationary spans ({uploaded_rows} < {vp_h})"
            );
            win.present_damage(&dst.pixels, win_w, win_h, res.gpu_shift, &res.dirty_boxes, None);
        }
        let PlatformWindow::Headless(hw) = &win else {
            panic!("expected HeadlessWindow");
        };
        assert_eq!(
            hw.framebuffer, dst.pixels,
            "full_w (fixed topbar + footer) multi-delta coalescing must keep GPU backbuffer 100% identical to CPU painter"
        );

        // --- Sub-case C: Delta sequence gap (`cached seq 6` + gapped delta `8 -> 9`) ---
        // Must request a fresh full repaint while preserving valid cached viewport pixels
        // (`self.frame == None`, `did_full == false`) without flashing a solid placeholder!
        let snapshot_before_gap = dst.pixels.clone();
        let gapped = make_partial_delta(9, 8, None, &[(10, 30)], &|x, r| 0xFF99_0000 | (r << 8) | x);
        {
            let client = tab.worker.as_mut().expect("worker client");
            assert!(client.frame.is_none());
            client.pending_deltas.push_back(gapped);
            let res = client.paint_viewport_damage(
                &mut dst,
                &mut fonts,
                vp,
                false,
                true,
                false,
                crate::i18n::Language::En,
                Some(6),
            );
            assert_eq!(res.new_seq, Some(6));
            assert!(res.gpu_shift.is_none());
            assert!(
                res.dirty_boxes.is_empty(),
                "delta gap recovery must keep valid cached viewport without uploading placeholder damage"
            );
            assert!(client.pending_deltas.is_empty());
        }
        assert_eq!(
            dst.pixels, snapshot_before_gap,
            "delta gap recovery must preserve valid cached viewport pixels without blanking"
        );
    }
}

#[cfg(test)]
mod worker_cache_scope_tests {
    use super::*;

    fn seed_image(scope: u64, url: &str) {
        let body = b"scope-image";
        let digest = crate::resource_cache::content_digest(body);
        let image = ferrum_image::ImageResource::from(ferrum_image::RgbaImage::new(1, 1));
        crate::resource_cache::store_image(
            scope,
            crate::resource_cache::scope_generation(scope),
            url,
            crate::resource_cache::variant_tag(&digest, body.len()),
            digest,
            body.len(),
            &image,
        );
    }

    #[test]
    fn renderer_reports_and_releases_sandboxed_iframe_scopes_on_teardown() {
        let _guard = crate::resource_cache::test_lock();
        let view = View {
            w: 400,
            h: 240,
            dark: false,
            reduced_motion: false,
            preserve_net_log: false,
            lang: crate::i18n::Language::En,
            caret: false,
            visible: true,
            focused: true,
            panel: None,
            gpu_video: false,
        };
        let pipe = Pipe::new(view);
        let url = Url::parse("about:blank").unwrap();
        let mut renderer = Renderer::new(
            pipe,
            1,
            url.clone(),
            HttpClient::new(),
            BrowserStorage::in_memory(),
            view,
            false,
            TabPopupInit::default(),
            None,
        );
        renderer.tab.install_html_document(
            url,
            r#"<!doctype html><body><iframe sandbox="" srcdoc="<p>sand</p>"></iframe></body>"#
                .into(),
            None,
            None,
            &mut renderer.store,
        );
        let mut scopes = Vec::new();
        for _ in 0..20 {
            renderer.tab.tick(&mut renderer.store);
            scopes.clear();
            renderer.tab.collect_cache_scopes(&mut scopes);
            if scopes
                .iter()
                .any(|&scope| crate::resource_cache::is_ephemeral_scope(scope))
            {
                break;
            }
        }
        let ephemeral = scopes
            .into_iter()
            .find(|&scope| crate::resource_cache::is_ephemeral_scope(scope))
            .expect("sandboxed iframe must own an ephemeral cache scope");
        seed_image(ephemeral, "https://ephemeral.example/frame.png");
        assert_eq!(crate::resource_cache::stats_for_scope(ephemeral).entries, 1);

        // The renderer reports its sandboxed-frame scopes through Status so
        // the UI shell can release them when the tab closes.
        let status = Status::new(&renderer.tab);
        assert!(
            status.cache_scopes.contains(&ephemeral),
            "renderer status must report its descendant ephemeral scopes"
        );

        // Dropping the renderer thread's state releases those scopes even if
        // the shell never received a final Status.
        drop(renderer);
        assert_eq!(
            crate::resource_cache::stats_for_scope(ephemeral).entries,
            0,
            "renderer teardown must release sandboxed iframe scopes"
        );
    }

    #[cfg(windows)]
    #[test]
    fn status_cache_scopes_wire_accepts_only_ephemeral_scopes() {
        let _guard = crate::resource_cache::test_lock();
        let url = Url::parse("about:blank").unwrap();
        let tab = Tab::empty(
            1,
            url,
            HttpClient::new(),
            &BrowserStorage::in_memory(),
            400.,
            300.,
        );
        let ephemeral = crate::resource_cache::ephemeral_scope();
        let mut status = Status::new(&tab);
        status.cache_scopes = vec![ephemeral];
        let out = Output {
            status: Some(status),
            ..Output::default()
        };
        let (update, _) = super::wire::Update::from_output(out, None, (0, 0), None, None, 0);
        let checked = update.checked(1).expect("ephemeral scopes are valid");
        assert_eq!(
            checked.status.expect("status").cache_scopes,
            vec![ephemeral]
        );

        let mut status = Status::new(&tab);
        status.cache_scopes = vec![12345];
        let out = Output {
            status: Some(status),
            ..Output::default()
        };
        let (update, _) = super::wire::Update::from_output(out, None, (0, 0), None, None, 0);
        assert!(
            update.checked(1).is_err(),
            "profile scopes in a renderer report must be rejected"
        );
    }
}
