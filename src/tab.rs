//! Browser Tab state & full asynchronous Page Pipeline:
//! Navigation -> HTTP Cache / Network Workers -> CSP / HSTS / Cookies -> HTML5 -> CSS3 -> JS/Wasm/WebGL -> Layout -> Paint.

/// Call before opening any profile, files or windows in a desktop binary.
/// The same executable hosts the restricted child on Windows.
///
/// On Windows this enables the process-per-document renderer: every
/// document lives in a restricted child process, so `Tab::bfcache` is not
/// used. Address-bar navigation and reload replace the child without
/// dispatching `pagehide`; full page-cache lifecycle support for that
/// renderer is a separate task.
pub fn initialize_desktop(){
    #[cfg(windows)]
    worker::process::enter();
}

/// Computes the per-tab sandboxed renderer memory limit from host physical RAM:
/// - `< 8 GiB` -> `2 GiB`
/// - `8..16 GiB` -> `3 GiB`
/// - `16..32 GiB` -> `4 GiB`
/// - `32..64 GiB` -> `6 GiB`
/// - `>= 64 GiB` -> `8 GiB`
/// - unknown / zero -> `4 GiB`
pub const fn tab_memory_limit_for_total_ram(total_ram_bytes: Option<u64>) -> u64 {
    const GIB: u64 = 1024 * 1024 * 1024;
    match total_ram_bytes {
        Some(0) | None => 4 * GIB,
        Some(total) if total < 8 * GIB => 2 * GIB,
        Some(total) if total < 16 * GIB => 3 * GIB,
        Some(total) if total < 32 * GIB => 4 * GIB,
        Some(total) if total < 64 * GIB => 6 * GIB,
        Some(_) => 8 * GIB,
    }
}

/// Per-pass caps for the completed-download drain (`drain_net_rx`). The
/// dynamic `net_budget_ms` slice starts only at first layout or media;
/// these bounds also cover the pre-layout phase and pathological bursts,
/// deferring the remainder to the next tick.
const NET_DRAIN_MAX_MESSAGES: usize = 96;
const NET_DRAIN_MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
const NET_DRAIN_MAX_MS: u128 = 24;

/// Returns the cached adaptive per-tab memory limit (in bytes) shared between
/// the Windows AppContainer Job Object and the DevTools `Performance` meter.
pub fn tab_memory_limit_bytes() -> u64 {
    static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        let total = ferrum_platform::system_memory_info().map(|info| info.total_bytes);
        tab_memory_limit_for_total_ram(total).min(usize::MAX as u64)
    })
}

/// Per-script AST memory budget for tab scripts, derived from the adaptive
/// per-tab memory limit: never below 256 MiB and never above 1 GiB.
pub(crate) fn tab_ast_budget() -> usize {
    ferrum_js::parser::ast_budget_for_memory_limit(tab_memory_limit_bytes())
}

mod input;
mod pointer;
pub(crate) mod pool;
pub mod inspector;
mod worker;
use worker::Command;
mod fonts;
mod images;
mod startup;
mod history;
mod bfcache;
mod frames;
mod view;
use std::rc::Rc;

use crate::i18n::Language;
use crate::pages::{
    generate_download_complete_page, generate_download_failed_page, generate_error_page,
    generate_image_error_page, generate_internal_page, generate_view_source_page,
};
use crate::storage::BrowserStorage;
use ferrum_css::{
    parse_stylesheet, ComputedStyle, InteractionState, MediaViewport, Stylesheet,
};
use ferrum_html::{parse_html, Document, NodeId};
use ferrum_image::{decode_image, decode_image_resource, ImageResource, RgbaImage};
use ferrum_js::{dispatch_dom_event, ConsoleEntry, DomEventInit, JsRuntime, LogLevel};
use ferrum_layout::{
    build_layout_tree, hit_test_webpage_styled, paint_dirty_rects_with_sprites, paint_select_popup,
    range_hit_at_point, select_popup_geometry, select_popup_geometry_for_anchor,
    select_popup_hit_item, HitResult, LayoutContext, LayoutTree, PaintWebpageParams, Rect,
    ScrollAxes, SearchMatch, SelectPopup, SelectPopupGeometry,
};
use ferrum_net::{
    extract_attachment_filename, CspPolicy, HttpClient, HttpRequest, HttpResponse, Url,
};
use ferrum_platform::{Clipboard, CursorIcon, Key, Modifiers, MouseButton};
use ferrum_render::{FontSystem, Painter};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum NetReqState {
    Queued = 0,
    Pending = 1,
    Streaming = 2,
    #[default]
    Done = 3,
    Failed = 4,
    Canceled = 5,
    Opaque = 6,
}

impl NetReqState {
    #[inline]
    pub fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Pending | Self::Streaming)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum NetInitiatorKind {
    Document = 0,
    Style = 1,
    Script = 2,
    Module = 3,
    Fetch = 4,
    Xhr = 5,
    Beacon = 6,
    Image = 7,
    Font = 8,
    Media = 9,
    Worker = 10,
    Iframe = 11,
    Preload = 12,
    #[default]
    Other = 13,
}

static NET_CLOCK_BASE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(windows)]
pub(crate) fn seed_net_clock_base_ms(base_ms: u64) {
    NET_CLOCK_BASE_MS.store(base_ms, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn net_clock_ms(at: std::time::Instant) -> u64 {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let origin = *EPOCH.get_or_init(std::time::Instant::now);
    NET_CLOCK_BASE_MS
        .load(std::sync::atomic::Ordering::Relaxed)
        .saturating_add(at.saturating_duration_since(origin).as_millis() as u64)
}

pub(crate) fn net_now_ms() -> u64 {
    net_clock_ms(std::time::Instant::now())
}

#[derive(Debug, Clone)]
pub struct NetLogEntry {
    pub id: u64,
    pub state: NetReqState,
    pub kind: NetInitiatorKind,
    pub method: String,
    pub url: String,
    pub status: u16,
    pub from_cache: bool,
    pub content_type: String,
    pub size_bytes: usize,
    pub encoded_body_size: usize,
    pub transfer_size: usize,
    pub started_ms: u64,
    pub duration_ms: u64,
    pub is_subframe: bool,
}

impl NetLogEntry {
    pub(crate) fn from_js_transfer(r: ferrum_js::Transfer, is_subframe: bool) -> Self {
        let state = match r.state {
            ferrum_js::TransferState::Queued => NetReqState::Queued,
            ferrum_js::TransferState::Pending => NetReqState::Pending,
            ferrum_js::TransferState::Streaming => NetReqState::Streaming,
            ferrum_js::TransferState::Done => NetReqState::Done,
            ferrum_js::TransferState::Failed => NetReqState::Failed,
            ferrum_js::TransferState::Canceled => NetReqState::Canceled,
            ferrum_js::TransferState::Opaque => NetReqState::Opaque,
        };
        let kind = match r.kind {
            ferrum_js::TransferKind::Document => NetInitiatorKind::Document,
            ferrum_js::TransferKind::Style => NetInitiatorKind::Style,
            ferrum_js::TransferKind::Script => NetInitiatorKind::Script,
            ferrum_js::TransferKind::Module => NetInitiatorKind::Module,
            ferrum_js::TransferKind::Fetch => NetInitiatorKind::Fetch,
            ferrum_js::TransferKind::Xhr => NetInitiatorKind::Xhr,
            ferrum_js::TransferKind::Beacon => NetInitiatorKind::Beacon,
            ferrum_js::TransferKind::Image => NetInitiatorKind::Image,
            ferrum_js::TransferKind::Font => NetInitiatorKind::Font,
            ferrum_js::TransferKind::Media => NetInitiatorKind::Media,
            ferrum_js::TransferKind::Worker => NetInitiatorKind::Worker,
            ferrum_js::TransferKind::Iframe => NetInitiatorKind::Iframe,
            ferrum_js::TransferKind::Preload => NetInitiatorKind::Preload,
            ferrum_js::TransferKind::Other => NetInitiatorKind::Other,
        };
        Self {
            id: r.id,
            state,
            kind,
            method: r.method,
            url: r.url,
            status: r.status,
            from_cache: r.from_cache,
            content_type: r.content_type,
            size_bytes: r.size_bytes,
            encoded_body_size: r.encoded_body_size,
            transfer_size: r.transfer_size,
            started_ms: net_clock_ms(r.started_at),
            duration_ms: r.duration_ms,
            is_subframe,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RenderTelemetry {
    pub js_eval_us: u32,
    pub js_timers_us: u32,
    pub js_raf_us: u32,
    pub js_events_us: u32,
    pub js_microtasks_obs_us: u32,
    pub js_gc_us: u32,
    pub style_us: u32,
    pub layout_us: u32,
    pub paint_us: u32,
    pub scroll_blit_hit: bool,
    pub dirty_pixels_pct: u8,
    pub style_recalcs: u32,
    pub layout_passes: u32,
    pub paint_passes: u32,
    pub scroll_blit_attempts: u32,
    pub scroll_blit_hits_window: u32,
    pub cum_js_us: u64,
    pub cum_style_us: u64,
    pub cum_layout_us: u64,
    pub cum_paint_us: u64,
}

impl RenderTelemetry {
    #[inline]
    pub fn js_total_us(&self) -> u32 {
        self.js_eval_us
            .saturating_add(self.js_timers_us)
            .saturating_add(self.js_raf_us)
            .saturating_add(self.js_events_us)
            .saturating_add(self.js_microtasks_obs_us)
            .saturating_add(self.js_gc_us)
    }

    #[inline]
    pub fn scroll_blit_hit_pct(&self) -> u8 {
        if self.scroll_blit_attempts == 0 {
            0
        } else {
            ((u64::from(self.scroll_blit_hits_window) * 100)
                / u64::from(self.scroll_blit_attempts))
            .min(100) as u8
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PerfLongTask {
    pub at_ms: u64,
    pub duration_us: u32,
    pub stage: u8,
    pub is_long_task: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Default)]
pub struct PerfSnapshot {
    pub js_eval_us: u32,
    pub js_timers_us: u32,
    pub js_raf_us: u32,
    pub js_events_us: u32,
    pub js_microtasks_obs_us: u32,
    pub js_gc_us: u32,
    pub style_us: u32,
    pub layout_us: u32,
    pub paint_us: u32,
    pub scroll_blit_hit: bool,
    pub scroll_blit_hit_pct: u8,
    pub dirty_pixels_pct: u8,
    pub gpu_nv12_active: bool,
    pub style_recalcs: u32,
    pub layout_passes: u32,
    pub paint_passes: u32,
    pub dom_nodes: u32,
    pub styled_nodes: u32,
    pub layout_boxes: u32,
    pub decoded_images: u32,
    pub active_subframes: u16,
    pub active_workers: u16,
    pub js_live_objects: u32,
    pub js_heap_bytes: u64,
    pub image_media_bytes: u64,
    pub long_tasks: Vec<PerfLongTask>,
}

/// `<link rel=stylesheet>` whose media query does not match the viewport:
/// the parser requests it only once the parser-blocking scripts before it
/// in document order have executed (Chrome 159, WPT preloader-link-media).
struct DeferredMediaCss {
    order_idx: usize,
    url: Url,
    link_nid: Option<NodeId>,
    owner: (NodeId, String),
    /// Number of initial parser-blocking scripts before this link.
    after_barriers: usize,
}

enum PendingScript {
    WaitForStyles(usize),
    Inline {
        nid: NodeId,
        code: String,
        pre_parsed: Option<mpsc::Receiver<Result<ferrum_js::PreParsedScript, String>>>,
    },
    External { seq: usize, nid: NodeId },
}

enum ReadyScript {
    PreParsed(Result<ferrum_js::PreParsedScript, String>, bool),
    Source { code: String, url: String, muted: bool },
    Failed(Option<String>),
}

/// A ready unordered `async` script whose delivery was deferred. Only
/// parser-inserted elements follow the parser's script queue before
/// executing; dynamic ones wait solely for microtask checkpoints.
struct DeferredAsyncScript {
    nid: NodeId,
    ready: ReadyScript,
    parser_inserted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PreloadAs {
    Style,
    Script,
    Image,
    Font,
    Fetch,
}

impl PreloadAs {
    fn parse(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "style" => Some(Self::Style),
            "script" => Some(Self::Script),
            "image" => Some(Self::Image),
            "font" => Some(Self::Font),
            "fetch" => Some(Self::Fetch),
            _ => None,
        }
    }

    fn resource_kind(self) -> ferrum_net::ResourceKind {
        match self {
            Self::Style => ferrum_net::ResourceKind::Style,
            Self::Script => ferrum_net::ResourceKind::Script,
            Self::Image => ferrum_net::ResourceKind::Image,
            Self::Font => ferrum_net::ResourceKind::Font,
            Self::Fetch => ferrum_net::ResourceKind::Fetch,
        }
    }

    fn requires_cors(self) -> bool {
        matches!(self, Self::Font | Self::Fetch)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PreloadCredentials {
    Omit,
    SameOrigin,
    Include,
}

impl From<ferrum_net::Credentials> for PreloadCredentials {
    fn from(c: ferrum_net::Credentials) -> Self {
        match c {
            ferrum_net::Credentials::Omit => Self::Omit,
            ferrum_net::Credentials::SameOrigin => Self::SameOrigin,
            ferrum_net::Credentials::Include => Self::Include,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PreloadCors {
    NoCors,
    Cors(PreloadCredentials),
}

#[allow(clippy::too_many_arguments)]
fn select_popup_geometry_for_parts(
    js: &JsRuntime,
    layout: &LayoutTree,
    frames: &frames::Host,
    elem_scroll_x: &HashMap<NodeId, f32>,
    elem_scroll_y: &HashMap<NodeId, f32>,
    scroll_x: f32,
    scroll_y: f32,
    zoom: f32,
    popup: &SelectPopup,
    fonts: &mut FontSystem,
    vp_rect: Rect,
) -> Option<SelectPopupGeometry> {
    let realm = js.active_realm_for_connected_node(popup.select_node)?;
    if realm == 0 {
        let offsets = ScrollAxes {
            x: elem_scroll_x,
            y: elem_scroll_y,
        };
        return select_popup_geometry(
            layout,
            fonts,
            popup,
            vp_rect,
            scroll_x,
            scroll_y,
            zoom,
            Some(&offsets),
        );
    }
    let anchor = frames::mirror_select_popup_anchor_parts(
        js,
        layout,
        frames,
        elem_scroll_x,
        elem_scroll_y,
        scroll_x,
        scroll_y,
        zoom,
        realm,
        popup.select_node,
        vp_rect,
    )?;
    Some(select_popup_geometry_for_anchor(
        anchor, fonts, popup, vp_rect, zoom,
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScrollOutcome {
    Prevented,
    Moved,
    Unhandled,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PreloadCspAuth {
    nonce: Option<String>,
    /// For scripts under CSP, `parser_inserted` (`'strict-dynamic'`) and
    /// `integrity` (hash-source allowlist) affect per-hop authorization.
    script_auth: Option<(bool, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PreloadKey {
    url: String,
    as_kind: PreloadAs,
    cors: PreloadCors,
    /// Present when the document has CSP so a preload authorized by a nonce,
    /// hash, or parser-inserted status cannot be reused across redirects by a
    /// consumer lacking equivalent authorization.
    csp_auth: Option<PreloadCspAuth>,
    /// A no-CORS request carrying `integrity` rejects cross-origin redirect
    /// hops in `ResourcePolicy::check`, so it must not share a no-integrity
    /// preload.
    no_cors_sri: bool,
}

impl PreloadKey {
    fn from_request(
        url: String,
        as_kind: PreloadAs,
        req: &HttpRequest,
        is_webfont: bool,
        has_csp: bool,
    ) -> Self {
        let cors = if is_webfont {
            // `HttpClient::fetch_font` always sends CORS with `Credentials::SameOrigin`.
            PreloadCors::Cors(PreloadCredentials::SameOrigin)
        } else {
            match req.resource.as_ref().and_then(|p| p.cors) {
                Some(creds) => PreloadCors::Cors(creds.into()),
                None => PreloadCors::NoCors,
            }
        };
        let csp_auth = has_csp.then(|| {
            let policy = req.resource.as_ref();
            let nonce = policy.and_then(|p| p.nonce.clone());
            let script_auth = (as_kind == PreloadAs::Script).then(|| {
                (
                    policy.is_none_or(|p| p.parser_inserted),
                    req.integrity.clone(),
                )
            });
            PreloadCspAuth { nonce, script_auth }
        });
        let no_cors_sri = matches!(cors, PreloadCors::NoCors) && !req.integrity.is_empty();
        Self {
            url,
            as_kind,
            cors,
            csp_auth,
            no_cors_sri,
        }
    }
}

struct PreloadedResource {
    response: Option<HttpResponse>,
    stylesheet: Option<Stylesheet>,
    decoded_image: Option<ImageResource>,
    decoded_font: Option<Arc<ferrum_render::TrueTypeFont>>,
    parsed_script: Option<Result<ferrum_js::PreParsedScript, String>>,
    ok: bool,
    /// The preload itself was fetched with `cache_mode: no-store` or
    /// credentials, so a consumer must not cache a re-parse of its bytes.
    no_store: bool,
}

fn rel_has_token(rel: &str, token: &str) -> bool {
    rel.split_ascii_whitespace()
        .any(|v| v.eq_ignore_ascii_case(token))
}

enum NetResourceKind {
    MainDocument,
    ViewSourceDocument { original_url: String },
    Stylesheet {
        order_idx: usize,
        link_nid: Option<NodeId>,
        owner: (NodeId, String),
    },
    ExternalScript {
        order_id: Option<usize>,
        script_nid: NodeId,
        /// True when the tokenizer (or `document.write` during parsing)
        /// inserted the element, so it follows the parser's script queue.
        /// Dynamically inserted unordered scripts execute as soon as ready.
        parser_inserted: bool,
    },
    Preload {
        key: PreloadKey,
        integrity: String,
    },
    Image { raw_src: String },
    SvgSprite,
    WebFont,
    Favicon,
}

impl NetResourceKind {
    fn is_media_asset(&self) -> bool {
        matches!(self,
            Self::Image { .. } | Self::Favicon | Self::SvgSprite
            | Self::Preload {
                key: PreloadKey { as_kind: PreloadAs::Image, .. },
                ..
            }
        )
    }

    fn worker_pool(&self) -> &'static pool::TabPool {
        if self.is_media_asset() || matches!(self, Self::WebFont | Self::Preload {
            key: PreloadKey { as_kind: PreloadAs::Font, .. }, ..
        }) {
            pool::TabPool::assets()
        } else {
            pool::TabPool::parser()
        }
    }
}

struct NetWorkerMsg {
    req_id: u64,
    started_at: std::time::Instant,
    generation: u64,
    kind: NetResourceKind,
    req_method: String,
    req_url: String,
    result: Result<HttpResponse, String>,
    decoded: Option<ImageResource>,
    favicon: Option<RgbaImage>,
    font: Option<Arc<ferrum_render::TrueTypeFont>>,
    stylesheet: Option<Stylesheet>,
    parsed_script: Option<Result<ferrum_js::PreParsedScript, String>>,
    from_preload: bool,
    /// Request used `cache_mode: no-store`; processed results are not cached.
    no_store: bool,
}

pub enum TabAction {
    None,
    OpenNewTab(ferrum_js::OpenTabRequest),
    TitleOrUrlChanged,
}

/// Creator metadata inherited when an unsandboxed `about:blank` document is
/// created or navigated to by an HTTP(S) initiator.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct BlankCreator {
    pub base_url: Option<Url>,
    pub origin: Option<String>,
}

ferrum_platform::wire_fields!(BlankCreator { base_url, origin });

/// Initialization metadata passed when creating a tab opened by page script or
/// a `<a target="...">` link (opener binding, initial `window.name`, inherited
/// iframe sandbox flags).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TabPopupInit {
    pub opener: Option<(u32, u64, u64)>,
    pub window_name: Option<String>,
    pub sandbox: Option<ferrum_js::PopupSandbox>,
    pub host_named_windows: Vec<(String, bool)>,
    /// Creator document's effective base URL (including `<base href>` / `pushState`)
    /// inherited by an unsandboxed initial `about:blank` popup.
    pub creator_base_url: Option<Url>,
    /// Creator document's serialized web origin inherited by an unsandboxed initial `about:blank` popup.
    pub creator_origin: Option<String>,
}

ferrum_platform::wire_fields!(TabPopupInit {
    opener,
    window_name,
    sandbox,
    host_named_windows,
    creator_base_url,
    creator_origin
});

/// One answer to a browser-issued right-button release. Menu placement
/// and available native commands are determined by the window.
pub(crate) struct ContextReply {
    pub serial: u64,
    pub allowed: bool,
    pub node: Option<usize>,
    pub link: Option<String>,
}

#[derive(Clone)]
pub(super) struct ActiveRangeDrag {
    pub(super) realm: u16,
    pub(super) node: NodeId,
    pub(super) initial_value: String,
    pub(super) changed: bool,
    pub(super) grab_offset_frac: f32,
}

#[derive(Clone)]
pub(super) struct ActiveVideoOverlay {
    pub dst_rect: Rect,
    pub clip_rect: Rect,
    pub frame: ferrum_platform::Nv12Frame,
}

struct RetainedScrollBuf {
    buf_ptr: usize,
    painter_w: u32,
    painter_h: u32,
    vp_x: i32,
    vp_y: i32,
    vp_w: i32,
    vp_h: i32,
    nav_gen: u64,
    layout_ptr: usize,
    styles_ptr: usize,
    paint_epoch: u64,
    doc_dirty_gen: u64,
    canvas_gen: u64,
    images_len: usize,
    fullscreen_len: usize,
    focused_hash: u64,
    active: Option<NodeId>,
    zoom_bits: u32,
    dark_mode: bool,
    caret_visible: bool,
    scroll_x_bits: u32,
    scroll_y: f32,
    elem_scroll: Vec<(NodeId, f32, f32)>,
    scroll_subrect: Rect,
    fixed_sticky_rects: Vec<Rect>,
    /// Viewport CSS-pixel rects of animated leaf/clipped transform nodes captured
    /// at this buffer's `scroll_y` BEFORE an in-place `update_layers` mutation so
    /// the next retained paint/scroll-blit erases their prior ghost position cleanly.
    pending_old_rects: Vec<Rect>,
    /// Per-buffer localized damage nodes (hover, paint-only animations, decoded
    /// images, main-doc video frames) so double/triple-buffered SHM slots each
    /// repaint every mutation cleanly instead of one buffer consuming damage
    /// needed by the other slots.
    pending_damage_nodes: Vec<NodeId>,
}

fn elem_scroll_snapshot(x: &HashMap<NodeId, f32>, y: &HashMap<NodeId, f32>) -> Vec<(NodeId, f32, f32)> {
    let mut out = Vec::with_capacity(x.len() + y.len());
    if x.is_empty() {
        out.extend(y.iter().map(|(&id, &y)| (id, 0., y)));
    } else {
        out.extend(y.iter().map(|(&id, &y)| (id, x.get(&id).copied().unwrap_or_default(), y)));
        out.extend(x.iter().filter_map(|(&id, &x)| (!y.contains_key(&id)).then_some((id, x, 0.))));
    }
    out.sort_unstable_by_key(|v| v.0.0);
    out
}

#[derive(Clone, Debug)]
struct SmoothScrollEntry {
    target: Option<NodeId>,
    vp_rect: Rect,
    screen_x: f32,
    screen_y: f32,
    rem_x: f32,
    rem_y: f32,
    last_step_at: Option<std::time::Instant>,
}

impl SmoothScrollEntry {
    #[inline]
    fn is_active(&self) -> bool {
        self.rem_x.abs() >= 0.5 || self.rem_y.abs() >= 0.5
    }
}

/// Exponential 60 Hz smooth wheel scroll animator (`τ ≈ 45 ms`), snapping each
/// vsync step to exact integer device pixels so `scroll_blit` stays exact-integer
/// while conserving total wheel travel per scroll target with zero drift or cross-target bleed.
#[derive(Clone, Debug, Default)]
pub struct SmoothWheelAnimator {
    entries: Vec<SmoothScrollEntry>,
}

impl SmoothWheelAnimator {
    const TAU_MS: f32 = 45.0;
    const FIRST_FRAME_DT_MS: f32 = 16.6667;
    const MAX_TARGETS: usize = 4;

    #[inline]
    pub fn is_active(&self) -> bool {
        self.entries.iter().any(SmoothScrollEntry::is_active)
    }

    pub fn cancel(&mut self) {
        self.entries.clear();
    }

    pub fn cancel_target(&mut self, target: Option<NodeId>) {
        self.entries.retain(|e| e.target != target);
    }

    fn take_step_axis(rem: &mut f32, alpha: f32) -> f32 {
        if rem.abs() < 0.5 {
            *rem = 0.0;
            return 0.0;
        }
        let step = if rem.abs() <= 1.5 {
            rem.round()
        } else {
            let raw = (*rem * alpha).round();
            let s = if raw == 0.0 { rem.signum() } else { raw };
            if *rem > 0.0 {
                s.min(rem.floor())
            } else {
                s.max(rem.ceil())
            }
        };
        *rem -= step;
        if rem.abs() < 0.5 {
            *rem = 0.0;
        }
        step
    }

    /// Adds a new wheel impulse for the document root (`target = None`) and returns
    /// the immediate integer-pixel first-frame step.
    pub fn add(
        &mut self,
        vp_rect: Rect,
        screen_x: f32,
        screen_y: f32,
        dx: f32,
        dy: f32,
        now: std::time::Instant,
    ) -> (f32, f32) {
        self.add_for_target(vp_rect, screen_x, screen_y, None, dx, dy, now)
    }

    /// Adds a new wheel impulse bound to a specific scroll target (`Some(node_id)`
    /// for an inner overflow container or `None` for the document root) so residual
    /// travel on one container never bleeds onto another when the pointer moves.
    #[allow(clippy::too_many_arguments)]
    pub fn add_for_target(
        &mut self,
        vp_rect: Rect,
        screen_x: f32,
        screen_y: f32,
        target: Option<NodeId>,
        dx: f32,
        dy: f32,
        now: std::time::Instant,
    ) -> (f32, f32) {
        let idx = if let Some(pos) = self.entries.iter().position(|e| e.target == target) {
            pos
        } else {
            if self.entries.len() >= Self::MAX_TARGETS {
                self.entries.remove(0);
            }
            self.entries.push(SmoothScrollEntry {
                target,
                vp_rect,
                screen_x,
                screen_y,
                rem_x: 0.0,
                rem_y: 0.0,
                last_step_at: None,
            });
            self.entries.len() - 1
        };
        let entry = &mut self.entries[idx];
        if entry.rem_x * dx < 0.0 {
            entry.rem_x = 0.0;
        }
        if entry.rem_y * dy < 0.0 {
            entry.rem_y = 0.0;
        }
        entry.rem_x += dx;
        entry.rem_y += dy;
        entry.vp_rect = vp_rect;
        entry.screen_x = screen_x;
        entry.screen_y = screen_y;
        let dt_ms = entry
            .last_step_at
            .map_or(Self::FIRST_FRAME_DT_MS, |t| {
                let elapsed = now.saturating_duration_since(t).as_secs_f32() * 1000.0;
                elapsed.clamp(Self::FIRST_FRAME_DT_MS * 0.5, 50.0)
            });
        let alpha = 1.0 - (-dt_ms / Self::TAU_MS).exp();
        let sx = Self::take_step_axis(&mut entry.rem_x, alpha);
        let sy = Self::take_step_axis(&mut entry.rem_y, alpha);
        let active = entry.is_active();
        entry.last_step_at = if active { Some(now) } else { None };
        if !active {
            self.entries.remove(idx);
        }
        (sx, sy)
    }

    /// Advances all active scroll targets for the current vsync timestamp `now`,
    /// returning `(target, vp_rect, screen_x, screen_y, step_x, step_y)` for each
    /// target that moved by at least 1 integer pixel.
    pub fn advance_all(
        &mut self,
        now: std::time::Instant,
    ) -> Vec<(Option<NodeId>, Rect, f32, f32, f32, f32)> {
        let mut steps = Vec::new();
        let mut i = 0;
        while i < self.entries.len() {
            let entry = &mut self.entries[i];
            if !entry.is_active() {
                self.entries.remove(i);
                continue;
            }
            let dt_ms = entry
                .last_step_at
                .map_or(Self::FIRST_FRAME_DT_MS, |t| {
                    now.saturating_duration_since(t).as_secs_f32() * 1000.0
                });
            if dt_ms < 4.0 {
                i += 1;
                continue;
            }
            let alpha = 1.0 - (-dt_ms.min(50.0) / Self::TAU_MS).exp();
            let sx = Self::take_step_axis(&mut entry.rem_x, alpha);
            let sy = Self::take_step_axis(&mut entry.rem_y, alpha);
            let active = entry.is_active();
            entry.last_step_at = if active { Some(now) } else { None };
            if sx != 0.0 || sy != 0.0 {
                steps.push((entry.target, entry.vp_rect, entry.screen_x, entry.screen_y, sx, sy));
            }
            if !active {
                self.entries.remove(i);
            } else {
                i += 1;
            }
        }
        steps
    }

    /// Advances the primary active target for the current vsync timestamp `now`.
    pub fn advance(&mut self, now: std::time::Instant) -> Option<(Rect, f32, f32, f32, f32)> {
        self.advance_all(now)
            .into_iter()
            .next()
            .map(|(_, vp, x, y, sx, sy)| (vp, x, y, sx, sy))
    }
}

#[derive(Clone, Debug)]
struct PendingPassiveWheel {
    target: Option<NodeId>,
    client_x: f32,
    client_y: f32,
    offset_x: f32,
    offset_y: f32,
    buttons: i32,
    mods: Modifiers,
    delta_x: f32,
    delta_y: f32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TabPaintDamage {
    pub incremental: bool,
    pub scroll_shift: Option<ferrum_platform::GpuScrollShift>,
    pub dirty_spans: Vec<(u32, u32)>,
}

fn damage_rect_of(r: Rect) -> ferrum_render::DamageRect {
    ferrum_render::DamageRect::new(r.x, r.y, r.width, r.height)
}

fn rect_of_damage(d: ferrum_render::DamageRect) -> Rect {
    Rect {
        x: d.x,
        y: d.y,
        width: d.width,
        height: d.height,
    }
}

fn rects_to_viewport_row_spans(rects: &[Rect], vp_y: i32, vp_h: i32) -> Vec<(u32, u32)> {
    let damage: Vec<ferrum_render::DamageRect> = rects.iter().copied().map(damage_rect_of).collect();
    ferrum_render::damage_row_spans(&damage, vp_y, vp_h)
}

/// Fingerprint of everything that can change the result of the whole-DOM
/// `<img>` / `<link>` discovery scans. The layout generation alone only covers
/// structural/text/other-attribute mutations; arena identity, theme,
/// reduced-motion and scripting mode also select `<picture><source media>`,
/// `srcset` candidates and `<link media>` preloads. Putting them in the key
/// keeps the caches valid even when a manual reset point is missed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScanKey {
    epoch: u64,
    layout_generation: u64,
    viewport_w: u32,
    viewport_h: u32,
    zoom: u32,
    dark_mode: bool,
    reduced_motion: bool,
    js_enabled: bool,
}

pub struct Tab {
    worker: Option<Box<worker::Client>>,
    page_visible: bool,
    page_focused: bool,
    pub id: u32,
    frames: frames::Host,
    pub title: String,
    pub url: Url,
    pub resolve_base_url: Url,
    pub raw_html: String,
    pub favicon: Option<RgbaImage>,
    pub tls_info: Option<String>,
    pub http_version: Option<ferrum_net::HttpVersion>,
    pub csp: Option<CspPolicy>,
    cross_origin_isolated: bool,
    js_profiling_allowed: bool,
    /// Whether the current document response permits caching processed
    /// results of its inline scripts (`no-store`/`private`/credentials forbid it).
    document_cacheable: bool,
    pub loaded_from_cache: bool,

    pub history: Vec<Url>,
    pub history_idx: usize,
    entries: Vec<history::Entry>,
    pub(crate) restore_scroll: Option<(f32,f32)>,

    pub http: HttpClient,
    /// Profile-scoped key for the shared processed-resource cache.
    resource_cache_scope: u64,
    /// UI-process owner token for this tab tree's ephemeral cache ranges.
    ephemeral_owner: u64,
    /// Host-issued ephemeral base range for opaque contexts of this tab.
    ephemeral_scope_base: u64,
    /// Ephemeral descendant scopes reported by this tab's renderer thread.
    /// A UI shell has no iframe tree of its own; sandboxed iframes live in
    /// the renderer's `Tab`, so the renderer reports their scopes for the
    /// shell's tab-close and last-tab cleanup.
    worker_cache_scopes: Vec<u64>,
    tx: Sender<NetWorkerMsg>,
    rx: Receiver<NetWorkerMsg>,
    loading: Arc<()>,
    active_downloads: usize,
    queue: startup::Downloads,
    pub nav_generation: u64,
    /// Next never-reused document generation after a page-cache restore.
    pub(super) next_document_generation: u64,
    /// HTTP method of the request that loaded the committed document.
    pub(super) document_method: String,
    /// True when the committed document's response carried
    /// `Cache-Control: no-store`; such a document must not enter the page cache.
    pub(super) document_no_store: bool,
    /// HTTP method of the navigation request being installed right now.
    navigation_method: String,
    /// True when the response for the navigation request being installed
    /// carried `Cache-Control: no-store`; applied to `document_no_store` once
    /// the new document commits.
    navigation_no_store: bool,
    /// Document generation for which pagehide was already dispatched.
    pub(super) pagehide_emitted_gen: Option<u64>,
    /// True when the current document was restored from the in-process page
    /// cache (distinct from HTTP cache provenance in `loaded_from_cache`).
    restored_from_bfcache: bool,
    pub(super) doc_committed_gen: Option<u64>,
    pub(super) synced_parent_doc_gen: Option<u64>,
    fetch_generation: u64,
    allow_fullscreen: bool,
    pub(super) permissions_policy: ferrum_js::fullscreen::PermissionsPolicy,
    navigation_started: std::time::Instant,
    navigation_network: Option<(ferrum_net::NetworkTiming, u16)>,
    pub pending_requests: usize,
    pub(super) pending_css_requests: usize,
    /// Standalone `<link rel="preload">` requests in flight. Tracked separately
    /// from `pending_requests` so speculative preloads do not delay `window.onload`
    /// or `document.readyState === "complete"` (HTML spec).
    pending_preload_requests: usize,
    pub net_logs: Vec<NetLogEntry>,
    pub(super) net_ledger_gen: u64,
    pub(super) preserve_net_log: bool,
    pub telemetry: RenderTelemetry,
    pub(super) telemetry_seq: u32,
    pub(super) retained_child_long_tasks: Vec<(std::time::Instant, PerfLongTask)>,
    last_ram_poll: Option<std::time::Instant>,
    cached_ram_bytes: (u64, u64),

    pub external_stylesheets: Vec<(usize, Rc<Stylesheet>)>,
    /// `<link rel=stylesheet>` with a non-matching media query: fetched
    /// once the parser-blocking scripts before it have executed.
    deferred_media_css: Vec<DeferredMediaCss>,
    /// Parser-blocking scripts from the initial document scan that have not
    /// executed yet; their completion advances `parser_barriers_done`.
    static_parser_barriers: HashSet<NodeId>,
    /// Initial parser-blocking scripts completed in document order.
    parser_barriers_done: usize,
    /// A static barrier finished executing and its document.write scripts
    /// must drain before stylesheets behind it are requested.
    pending_barrier_completion: bool,
    pub(super) preserved_mirror_css: HashMap<String, Rc<Stylesheet>>,
    pub stylesheets: Vec<(usize, Rc<Stylesheet>)>,
    has_hover_rules: bool,
    has_fixed_bg: bool,
    pub(super) hover_style_dirty: bool,
    pub(super) hover_changed_nodes: Vec<NodeId>,
    wheel_retest_after: Option<std::time::Instant>,
    pub styles: Rc<HashMap<NodeId, ComputedStyle>>,
    pub images: HashMap<String, ImageResource>,
    /// Bumped whenever `images` content changes in a way layout can see
    /// (inserted, replaced or cleared entries). Incremental layout compares
    /// it against the fingerprint of the previous pass.
    pub(super) images_layout_revision: u64,
    fetched_bg_urls: HashSet<String>,
    fetched_css_urls: HashSet<(NodeId,String)>,
    fetched_img_urls: HashSet<String>,
    preloaded_resources: HashMap<PreloadKey, PreloadedResource>,
    in_flight_preloads: HashMap<PreloadKey, Vec<(NodeId, HttpRequest)>>,
    preload_consumers: HashMap<PreloadKey, Vec<(HttpRequest, NetResourceKind)>>,
    preload_links: HashMap<NodeId, PreloadKey>,
    pending_link_events: VecDeque<(NodeId, &'static str, Option<PreloadKey>)>,
    last_link_scan: Option<ScanKey>,
    /// DOM/viewport/preference fingerprint of the last image-source scan;
    /// class/style-only mutations bump the generations without adding or
    /// changing `<img>` nodes, so a repeat scan under the same key is skipped.
    last_eager_image_scan: Option<ScanKey>,
    image_queue: images::ImageQueue,
    image_animations: images::ImageAnimations,
    window_load_fired: bool,
    document_interactive: bool,
    ordered_scripts: VecDeque<PendingScript>,
    blocking_styles: Vec<(usize, NodeId)>,
    defer_scripts: VecDeque<(usize, NodeId)>,
    dynamic_ordered_scripts: std::collections::BTreeMap<usize, VecDeque<(usize, NodeId)>>,
    scripts_ready: HashMap<usize, ReadyScript>,
    next_script_seq: usize,
    dom_load_events_fired: bool,
    /// readyState `complete` + loadEventStart announced; the window
    /// `load` event itself may still wait for a settled checkpoint.
    complete_state_announced: bool,
    next_dynamic_style_order: usize,
    font_set: fonts::FontSet,
    pub svg_cache: HashMap<ferrum_layout::SvgCacheKey, RgbaImage>,
    svg_cache_dark_mode: bool,
    svg_cache_fingerprints: HashMap<NodeId, u64>,
    svg_sprites: Rc<ferrum_image::svg::SvgSprites>,
    pub layout: Option<Rc<LayoutTree>>,
    pub js: Option<JsRuntime>,
    session_storage: ferrum_js::StorageNamespace,
    pdf_doc: Option<(String, crate::pdf::PdfDocument, usize, f32)>,

    pub interaction: InteractionState,
    pub hovered_link: Option<String>,
    pub mouse_buttons_mask: i32,
    pub(crate) context_reply: Option<ContextReply>,
    preferences_request: u64,
    pub(crate) preferences_pending: bool,
    pointer: pointer::Pointer,
    press_target: Option<NodeId>,
    active_range: Option<ActiveRangeDrag>,
    pub select_popup: Option<SelectPopup>,
    popup_click_consumed: bool,
    popup_open_origin: Option<(f32, f32)>,
    suppress_char: bool,
    edited_field: Option<NodeId>,
    pub inspected_node: Option<NodeId>,

    // Webpage drag text selection
    pub selecting_text: bool,
    pub sel_anchor_page: Option<(f32, f32)>,
    pub sel_rects: Vec<Rect>,
    pub selected_text: String,

    pub scroll_x: f32,
    pub scroll_y: f32,
    pub elem_scroll_x: HashMap<NodeId, f32>,
    pub elem_scroll_y: HashMap<NodeId, f32>,
    pub zoom: f32,
    pub pinned: bool,
    pub muted: bool,
    pub group_id: Option<u64>,
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub dark_mode: bool,
    pub reduced_motion: bool,
    pub language: Language,
    pub js_enabled: bool,

    pub search_matches: Vec<SearchMatch>,
    pub active_match: Option<usize>,
    pending_fragment: Option<String>,

    pub needs_style_and_layout: bool,
    pub needs_repaint: bool,
    /// A visible `<progress>` without a `value` attribute is animating its
    /// indeterminate sweep; drives 60 Hz repaint scheduling.
    progress_animation_active: bool,
    pub(super) last_paint_animation_time_ms: f64,
    pub(super) video_only_nodes: Vec<NodeId>,
    pub(super) deferred_tick_work: bool,
    /// Ready `async` scripts deferred because the previous script's
    /// bounded checkpoint still had Promise jobs pending, or — for
    /// parser-inserted elements — because earlier parser-inserted
    /// scripts were still queued ahead of them.
    pending_async_scripts: Vec<DeferredAsyncScript>,
    gpu_video_overlay_enabled: bool,
    promoted_video_node: Option<NodeId>,
    paint_epoch: u64,
    retained_scroll_bufs: Vec<RetainedScrollBuf>,
    pub(crate) last_paint_damage: TabPaintDamage,
    scroll_blit_hits: u64,
    last_full_layout_at: Option<std::time::Instant>,
    last_full_js_tick_at: Option<std::time::Instant>,
    last_js_tick_at: Option<std::time::Instant>,
    last_js_tick_cost: std::time::Duration,
    layout_deferrable: bool,
    /// Queued passive `wheel` event batches coalesced per contiguous `(mods, target)`
    /// run and delivered in arrival order on frame tick without losing batches when a
    /// microtask checkpoint defers flushing.
    pending_passive_wheel: std::collections::VecDeque<PendingPassiveWheel>,
    smooth_wheel_enabled: bool,
    pub(super) smooth_scroll: SmoothWheelAnimator,
    net_waker: Option<Arc<dyn Fn() + Send + Sync>>,
    /// `(opener_tab_id, opener_nav_gen, popup_id)` when this tab was opened by
    /// script via `window.open()` without `noopener`.
    pub(crate) opener: Option<(u32, u64, u64)>,
    /// Additional `(caller_tab_id, caller_nav_gen, popup_id)` handle aliases
    /// bound when another tab reuses this browsing context via a named `window.open()`.
    pub(crate) popup_aliases: Vec<(u32, u64, u64)>,
    /// Calling browsing context's effective origin per popup alias (for SOP location sync).
    pub(crate) popup_alias_origins: HashMap<(u32, u64, u64), String>,
    /// `(opener_tab_id, opener_nav_gen)` for auxiliary tabs opened with a target
    /// browsing-context name (including `<a target="name">` without `noopener`),
    /// used to resolve subsequent named target navigations.
    pub(crate) named_opener: Option<(u32, u64)>,
    /// Whether this top-level tab was created by page script (`window.open` / target link)
    /// rather than directly by the browser UI (WHATWG HTML §7.2.3 script-closable).
    pub(crate) opened_by_script: bool,
    /// Last script-closability state synchronized to opener/alias handles.
    pub(crate) last_reported_script_closable: Option<bool>,
    /// Stable browsing-context group ID inherited by opener/named-linked tabs so
    /// closing an intermediate opener never disconnects surviving tabs in the group.
    pub(crate) browsing_group_id: u64,
    /// Browsing-context name (`window.name`) for this top-level tab.
    pub(crate) window_name: Option<String>,
    /// Last `window.name` synchronized back to opener/alias `named_popups` tables.
    pub(crate) last_reported_window_name: Option<String>,
    /// Last committed `(url, effective_origin)` synchronized back to opener/alias handles.
    pub(crate) last_reported_popup_location: Option<(String, String)>,
    /// Serialized effective origin of the opening browsing context (used to enforce
    /// same-origin policy when reporting live popup URLs to the opener).
    pub(crate) opener_origin: Option<String>,
    /// Live host-managed named windows `(name, script_closable)` reachable in this tab's group.
    pub(crate) host_named_windows: Vec<(String, bool)>,
    /// Last `host_named_windows` snapshot and `nav_generation` sent to this tab / worker.
    pub(crate) last_synced_host_names: Vec<(String, bool)>,
    pub(crate) last_synced_host_gen: u64,
    /// Inherited sandbox restrictions active on this tab or host-managed iframe.
    pub(crate) popup_sandbox: Option<ferrum_js::PopupSandbox>,
    /// Creator document base URL inherited by an unsandboxed initial `about:blank` popup.
    pub(crate) creator_base_url: Option<Url>,
    /// Creator document web origin inherited by an unsandboxed initial `about:blank` popup.
    pub(crate) creator_origin: Option<String>,
    /// Popup IDs opened by this browsing context's own JS runtime, retained across
    /// document replacements in host-managed iframes so popup messages can rebind.
    pub(super) owned_popup_ids: Vec<u64>,
    pending_open_tabs: VecDeque<(u64, ferrum_js::OpenTabRequest, bool)>,
    pending_popup_ops: VecDeque<(u64, u64, ferrum_js::PopupOp)>,
    pending_popup_messages: VecDeque<(ferrum_js::PopupSource, Vec<u8>, String, String)>,
    bfcache: bfcache::Store,
}

/// Fingerprint of the current pass inputs for incremental layout.
fn layout_fingerprint(
    js: &mut JsRuntime,
    styles: &Rc<HashMap<NodeId, ComputedStyle>>,
    images: &HashMap<String, ImageResource>,
    interaction: &InteractionState,
    sheets: &[Rc<Stylesheet>],
    css_vp: MediaViewport,
) -> ferrum_layout::LayoutFingerprint {
    let mut fp = {
        let probe = LayoutContext {
            doc: &js.doc,
            styles,
            fonts: &mut js.fonts,
            images,
            viewport_w: css_vp.width,
            viewport_h: css_vp.height,
        };
        ferrum_layout::compute_fingerprint(
            &probe,
            sheets,
            js.view.images_layout_revision,
            interaction,
            css_vp.dark_mode,
            css_vp.reduced_motion,
        )
    };
    fp.animations_active = js.has_full_layout_animations(styles);
    fp.style_feedback = js.view.cascade.has_sizes()
        || js.view.cascade.has_container_type();
    let layout_affecting = js.has_layout_affecting_animations(styles);
    let summary_valid = js.view.cascade.summary_valid();
    fp.style_checks_cached = summary_valid && !layout_affecting;
    if fp.style_checks_cached {
        fp.has_ch_dimensions = js.view.cascade.has_ch_dimensions();
        fp.has_inline_relative_ruby = js.view.cascade.has_inline_relative_or_ruby();
        fp.has_float = js.view.cascade.has_float();
    }
    fp
}

/// Attempts an in-place incremental relayout of the current tree. Field
/// borrows are passed individually so the caller keeps `js` and tab state
/// simultaneously borrowed. Returns `None` (with the previous tree restored)
/// when the update is refused; the caller falls back to a full rebuild.
fn try_incremental_layout(
    js: &mut JsRuntime,
    layout: &mut Option<Rc<LayoutTree>>,
    prev_styles: &Rc<HashMap<NodeId, ComputedStyle>>,
    styles: &mut Rc<HashMap<NodeId, ComputedStyle>>,
    images: &HashMap<String, ImageResource>,
    interaction: &InteractionState,
    sheets: &[Rc<Stylesheet>],
    css_vp: MediaViewport,
) -> Option<Rc<LayoutTree>> {
    let Some(mut rc) = layout.take() else {
        return None;
    };
    // The script snapshot pins the tree; drop it so `make_mut` mutates in
    // place instead of deep-cloning.
    js.view.layout = None;
    let mut prev_layout_styles = Rc::clone(prev_styles);
    let mut applied = 0u32;
    let mut failed = false;
    // Container queries feed measured contents back into the cascade: repeat
    // the incremental pass for changed container sizes instead of rebuilding
    // the whole tree.
    for round in 0..=8u32 {
        let fp = layout_fingerprint(js, styles, images, interaction, sheets, css_vp);
        // Plan while the tree is still shared: an ineligible pass must not pay
        // for the `Rc::make_mut` deep clone.
        let plan = match ferrum_layout::plan_update(
            &rc,
            &LayoutContext {
                doc: &js.doc,
                styles: &**styles,
                fonts: &mut js.fonts,
                images,
                viewport_w: css_vp.width,
                viewport_h: css_vp.height,
            },
            &fp,
            Some(prev_layout_styles.as_ref()),
        ) {
            Ok(p) => p,
            Err(_) => {
                failed = true;
                break;
            }
        };
        let tree = Rc::make_mut(&mut rc);
        ferrum_layout::apply_update(
            tree,
            LayoutContext {
                doc: &js.doc,
                styles: &**styles,
                fonts: &mut js.fonts,
                images,
                viewport_w: css_vp.width,
                viewport_h: css_vp.height,
            },
            Some(&mut js.view.text_layout),
            plan,
        );
        tree.fingerprint = Some(fp);
        // Dropped subtrees' text-cache entries must go: cache keys are
        // text-node ids, and dead entries accumulate toward the limits.
        js.view.text_layout.remove_entries(&tree.pruned_dom_ids);
        applied += 1;
        if round >= 8
            || !(js.view.cascade.has_sizes() || js.view.cascade.has_container_type())
        {
            break;
        }
        let sizes = rc.container_sizes();
        if !js.view.cascade.update_sizes(sizes) {
            break;
        }
        let mut next = js.view.cascade.compute(
            &js.doc,
            sheets,
            css_vp,
            &js.view.sources.interaction,
        );
        js.settle_styles(&mut next, sheets);
        prev_layout_styles = Rc::clone(styles);
        *styles = Rc::new(next);
    }
    if failed {
        if applied == 0 {
            *layout = Some(rc);
        }
        return None;
    }
    if applied == 0 {
        *layout = Some(rc);
        return None;
    }
    Some(rc)
}

impl Tab {
    pub fn new(
        id: u32,
        initial_url: Url,
        http: HttpClient,
        storage: &mut BrowserStorage,
        viewport_w: f32,
        viewport_h: f32,
    ) -> Self {
        Self::new_with_request(
            id,
            HttpRequest::get(initial_url),
            http,
            storage,
            viewport_w,
            viewport_h,
            TabPopupInit::default(),
            None,
        )
    }

    pub(crate) fn new_with_request(
        id: u32,
        initial_request: HttpRequest,
        http: HttpClient,
        storage: &mut BrowserStorage,
        viewport_w: f32,
        viewport_h: f32,
        popup: TabPopupInit,
        session_storage: Option<ferrum_js::StorageNamespace>,
    ) -> Self {
        let mut tab = Self::empty(
            id,
            initial_request.url.clone(),
            http,
            storage,
            viewport_w,
            viewport_h,
        );
        if let Some(session) = session_storage {
            tab.session_storage = session;
        }
        let initial_blank = (popup.creator_base_url.is_some() || popup.creator_origin.is_some())
            .then(|| BlankCreator {
                base_url: popup.creator_base_url.clone(),
                origin: popup.creator_origin.clone(),
            });
        let opaque = popup.sandbox.is_some_and(|sb| !sb.allow_same_origin);
        tab.apply_popup_init(popup);
        if opaque {
            // A sandboxed opaque popup has its own cookies/cache; it must not
            // share processed artifacts with the embedding profile either.
            tab.ensure_ephemeral_base();
            tab.resource_cache_scope =
                crate::resource_cache::ephemeral_scope_for(tab.ephemeral_scope_base);
        }
        tab.send_request_with_blank_creator(initial_request, true, initial_blank, storage);
        tab
    }

    /// Profile or ephemeral scope that owns this tab's processed-resource cache.
    #[cfg(test)]
    pub(crate) fn cache_scope(&self) -> u64 {
        self.resource_cache_scope
    }

    /// UI-process token owning this tab tree's ephemeral cache ranges.
    pub(crate) fn ephemeral_owner(&self) -> u64 {
        self.ephemeral_owner
    }

    /// Allocates a host ephemeral base range for this tab when it has none
    /// (top-level tabs in the UI/headless process). Renderer document tabs
    /// already carry the base installed from `Init`.
    pub(crate) fn ensure_ephemeral_base(&mut self) {
        if self.ephemeral_scope_base == 0 {
            if self.ephemeral_owner == 0 {
                self.ephemeral_owner = crate::resource_cache_host::next_ephemeral_owner();
            }
            self.ephemeral_scope_base =
                crate::resource_cache_host::allocate_ephemeral_scope_base(self.ephemeral_owner);
        }
    }

    /// Appends this tab's and every embedded descendant's processed-resource
    /// cache scope to `out`.
    pub(crate) fn collect_cache_scopes(&self, out: &mut Vec<u64>) {
        out.push(self.resource_cache_scope);
        out.extend_from_slice(&self.worker_cache_scopes);
        for child in self.frames.child_tabs() {
            child.collect_cache_scopes(out);
        }
    }

    /// Appends the ephemeral scopes owned by this tab's descendant frame
    /// tree (including the tab's own scope when it is an opaque context).
    /// A renderer reports this list to the UI shell for tab-close cleanup.
    pub(crate) fn ephemeral_cache_scopes(&self) -> Vec<u64> {
        // Fast path for the common page with no sandboxed frames: skip the
        // allocation on every rendered frame.
        if !crate::resource_cache::is_ephemeral_scope(self.resource_cache_scope)
            && self.frames.child_tabs().next().is_none()
        {
            return Vec::new();
        }
        let mut all = Vec::new();
        self.collect_cache_scopes(&mut all);
        let mut out: Vec<u64> = all
            .into_iter()
            .filter(|&scope| crate::resource_cache::is_ephemeral_scope(scope))
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Replaces the ephemeral scopes reported by this tab's background
    /// renderer. Scopes no longer referenced by any tab of this tree are
    /// released immediately.
    pub(crate) fn replace_worker_cache_scopes(&mut self, scopes: Vec<u64>) {
        let mut next: Vec<u64> = scopes
            .into_iter()
            .filter(|&scope| crate::resource_cache::is_ephemeral_scope(scope))
            .collect();
        next.sort_unstable();
        next.dedup();
        let retired = std::mem::replace(&mut self.worker_cache_scopes, next);
        if retired.is_empty() {
            return;
        }
        let mut live = Vec::new();
        self.collect_cache_scopes(&mut live);
        crate::resource_cache::release_ephemeral_scopes(&retired, &live);
        crate::resource_cache_host::release_retired_ephemeral_scopes(&retired, &live);
    }

    /// Releases the ephemeral scopes of this tab and all descendants when
    /// its renderer thread is torn down (the renderer owns the actual frame
    /// tree of a worker tab). The host (L2) store of the same process is
    /// cleared of the same ephemeral scopes; when this runs in a renderer
    /// process, that is only the renderer-local unused store (the host
    /// process releases the document base range through
    /// `resource_cache_host::release_ephemeral_base` instead).
    pub(crate) fn release_ephemeral_cache_scopes(&self) {
        let mut scopes = Vec::new();
        self.collect_cache_scopes(&mut scopes);
        crate::resource_cache::release_ephemeral_scopes(&scopes, &[]);
        crate::resource_cache_host::release_retired_ephemeral_scopes(&scopes, &[]);
    }

    /// Releases ephemeral scopes of dropped child tabs that no surviving tab
    /// of this tree references. Profile scopes are shared and stay.
    pub(crate) fn release_dropped_child_scopes(&self, retired: &[u64]) {
        let mut live = Vec::new();
        self.collect_cache_scopes(&mut live);
        crate::resource_cache::release_ephemeral_scopes(retired, &live);
        crate::resource_cache_host::release_retired_ephemeral_scopes(retired, &live);
    }

    pub(super) fn apply_popup_init(&mut self, popup: TabPopupInit) {
        self.opener = popup.opener;
        self.last_reported_window_name = popup.window_name.clone();
        self.window_name = popup.window_name;
        self.popup_sandbox = popup.sandbox;
        self.creator_base_url = popup.creator_base_url;
        self.creator_origin = popup.creator_origin;
        self.host_named_windows = popup.host_named_windows;
        if let Some(sb) = popup.sandbox {
            self.js_enabled &= sb.allow_scripts;
        }
    }

    pub(crate) fn matches_popup_key(&self, key: (u32, u64, u64)) -> bool {
        self.opener == Some(key) || self.popup_aliases.contains(&key)
    }

    /// Returns this tab's effective serialized web origin for popup SOP checks.
    /// Resolves a host-managed child iframe's named `OpenTabRequest` against this
    /// tab's own `window.name` when the child is same-origin, preventing duplicate
    /// top-level tabs and honoring top-navigation sandbox restrictions.
    pub(super) fn try_resolve_child_named_open(
        &mut self,
        child_opaque: bool,
        child_origin: &str,
        allows_top_uncond: bool,
        allows_top_activated: bool,
        req: &ferrum_js::OpenTabRequest,
        user_activation: bool,
        storage: &mut BrowserStorage,
    ) -> bool {
        let Some(ref target_name) = req.window_name else {
            return false;
        };
        if target_name.is_empty()
            || self.current_window_name().as_deref() != Some(target_name.as_str())
        {
            return false;
        }
        let self_origin = self.effective_origin();
        if child_opaque || self_origin == "null" || child_origin != self_origin {
            return false;
        }
        let can_nav = if self.frames.context.is_none() {
            allows_top_uncond || (user_activation && allows_top_activated)
        } else {
            true
        };
        if let Some(pid) = req.popup_id {
            let key = (self.id, self.nav_generation, pid);
            if !self.matches_popup_key(key) {
                if self.popup_aliases.len() < 32 {
                    self.popup_aliases.push(key);
                    let alias_origin = if req.sandbox.is_none_or(|sb| sb.allow_same_origin) {
                        req.creator_origin
                            .clone()
                            .filter(|o| !o.is_empty() && o != "null")
                    } else {
                        None
                    };
                    if let Some(ref ao) = alias_origin {
                        self.popup_alias_origins.insert(key, ao.clone());
                    }
                    if !self.is_script_closable() {
                        self.mark_popup_closable_recursive(pid, false);
                    }
                    if let Some((target_url, target_origin)) = self.committed_popup_location() {
                        if target_origin != "null"
                            && alias_origin.as_deref() == Some(target_origin.as_str())
                        {
                            self.mark_popup_navigated_recursive(pid, &target_url, &target_origin);
                        } else {
                            self.mark_popup_navigated_recursive(pid, "", "null");
                        }
                    }
                } else {
                    self.mark_popup_closed_recursive(pid);
                }
            }
        }
        if can_nav && req.navigate_if_reused && self.is_allowed_open_target(&req.url) {
            self.last_reported_popup_location = None;
            let blank_creator = (req.url.scheme == "about"
                && req.url.opaque.as_deref() == Some("blank")
                && self.popup_sandbox.is_none_or(|sb| sb.allow_same_origin))
            .then(|| BlankCreator {
                base_url: req.creator_base_url.clone().or_else(|| {
                    req.initiator_url
                        .as_ref()
                        .filter(|u| matches!(u.scheme.as_str(), "http" | "https"))
                        .cloned()
                }),
                origin: req.creator_origin.clone().or_else(|| {
                    req.initiator_url
                        .as_ref()
                        .filter(|u| matches!(u.scheme.as_str(), "http" | "https"))
                        .map(Url::web_origin)
                }),
            })
            .filter(|bc| bc.base_url.is_some() || bc.origin.is_some());
            let http_req = req.clone().into_http_request();
            self.send_request_with_blank_creator(http_req, true, blank_creator, storage);
            self.needs_style_and_layout = true;
            self.needs_repaint = true;
        }
        true
    }

    pub(crate) fn effective_origin(&self) -> String {
        if self.popup_sandbox.is_some_and(|sb| !sb.allow_same_origin) {
            return String::from("null");
        }
        if matches!(self.url.scheme.as_str(), "http" | "https") {
            return self.url.web_origin();
        }
        if self.url.scheme == "about"
            && self.url.opaque.as_deref() == Some("blank")
            && let Some(ref co) = self.creator_origin
        {
            return co.clone();
        }
        String::from("null")
    }

    /// Returns an independent deep snapshot of this tab's `sessionStorage` namespace
    /// for initializing a newly opened non-`noopener` popup browsing context.
    pub(crate) fn snapshot_session_storage(&self) -> ferrum_js::StorageNamespace {
        self.session_storage.deep_clone()
    }

    /// Returns whether this top-level tab is script-closable (WHATWG HTML §7.2.3):
    /// true if created by script or if its session history has at most one entry.
    pub(crate) fn is_script_closable(&self) -> bool {
        if self.opened_by_script {
            return true;
        }
        if self.worker.is_some() {
            !self.can_go_back() && !self.can_go_forward()
        } else {
            self.history.len() <= 1
        }
    }

    /// Returns whether this tab has committed its current document URL.
    pub(crate) fn committed_popup_location(&self) -> Option<(String, String)> {
        if let Some(w) = &self.worker {
            let committed = w.committed_url.as_ref()?;
            let origin = if self.popup_sandbox.is_some_and(|sb| !sb.allow_same_origin) {
                String::from("null")
            } else if matches!(committed.scheme.as_str(), "http" | "https") {
                committed.web_origin()
            } else if committed.scheme == "about"
                && committed.opaque.as_deref() == Some("blank")
                && let Some(ref co) = self.creator_origin
            {
                co.clone()
            } else {
                String::from("null")
            };
            return Some((committed.to_string(), origin));
        }
        if self.doc_committed_gen == Some(self.nav_generation) {
            return Some((self.url.to_string(), self.effective_origin()));
        }
        None
    }

    /// Returns the live top-level browsing-context name (`window.name`), reading
    /// directly from the active JS runtime when available.
    pub(crate) fn current_window_name(&self) -> Option<String> {
        if self.frames.context.is_none()
            && let Some(js) = &self.js
        {
            let name = ferrum_js::frames::window_name(js);
            return (!name.is_empty()).then_some(name);
        }
        self.window_name.clone()
    }

    fn empty(
        id: u32, initial_url: Url, mut http: HttpClient, storage: &BrowserStorage,
        viewport_w: f32, viewport_h: f32,
    ) -> Self {
        // Take a baseline before navigation so the first expensive style pass
        // can already see contention with other applications.
        ferrum_platform::system::cpu_saturated();
        http.cache_tab = Some(id);
        let (tx, rx) = mpsc::channel();
        let dark_mode = storage.settings.dark_mode;
        let reduced_motion = storage.settings.effective_reduced_motion();
        let language = storage.settings.language;
        let js_enabled = storage.settings.js_enabled;
        let zoom = storage.settings.default_zoom;
        let resource_cache_scope = storage.resource_cache_scope();

        Self {
            id,
            frames: frames::Host::default(),
            pending_async_scripts: Vec::new(),
            worker: None,
            page_visible: true,
            page_focused: true,
            title: language.strings().new_tab.to_owned(),
            url: initial_url.clone(),
            resolve_base_url: initial_url.clone(),
            raw_html: String::new(),
            favicon: None,
            tls_info: None,
            http_version: None,
            csp: None,
            cross_origin_isolated: false,
            js_profiling_allowed: false,
            document_cacheable: true,
            loaded_from_cache: false,
            history: Vec::new(),
            history_idx: 0,
            entries: Vec::new(),
            restore_scroll: None,
            http,
            resource_cache_scope,
            ephemeral_owner: if storage.ephemeral_owner != 0 {
                storage.ephemeral_owner
            } else {
                crate::resource_cache_host::next_ephemeral_owner()
            },
            ephemeral_scope_base: storage.ephemeral_scope_base,
            worker_cache_scopes: Vec::new(),
            tx,
            rx,
            loading: Arc::new(()),
            active_downloads: 0,
            queue: startup::Downloads::default(),
            nav_generation: 0,
            next_document_generation: 0,
            document_method: String::from("GET"),
            document_no_store: false,
            navigation_no_store: false,
            navigation_method: String::from("GET"),
            pagehide_emitted_gen: None,
            restored_from_bfcache: false,
            doc_committed_gen: None,
            synced_parent_doc_gen: None,
            fetch_generation: 0,
            allow_fullscreen: true,
            permissions_policy: Default::default(),
            navigation_started: std::time::Instant::now(),
            navigation_network: None,
            pending_requests: 0,
            pending_css_requests: 0,
            pending_preload_requests: 0,
            net_logs: Vec::new(),
            net_ledger_gen: 1,
            preserve_net_log: false,
            telemetry: RenderTelemetry::default(),
            telemetry_seq: 0,
            retained_child_long_tasks: Vec::new(),
            last_ram_poll: None,
            cached_ram_bytes: (0, 0),
            external_stylesheets: Vec::new(),
            deferred_media_css: Vec::new(),
            static_parser_barriers: HashSet::new(),
            parser_barriers_done: 0,
            pending_barrier_completion: false,
            preserved_mirror_css: HashMap::new(),
            stylesheets: Vec::new(),
            has_hover_rules: false,
            has_fixed_bg: false,
            hover_style_dirty: false,
            hover_changed_nodes: Vec::new(),
            wheel_retest_after: None,
            styles: Rc::default(),
            images: HashMap::new(),
            images_layout_revision: 0,
            fetched_bg_urls: HashSet::new(),
            fetched_css_urls: HashSet::new(),
            fetched_img_urls: HashSet::new(),
            preloaded_resources: HashMap::new(),
            in_flight_preloads: HashMap::new(),
            preload_consumers: HashMap::new(),
            preload_links: HashMap::new(),
            pending_link_events: VecDeque::new(),
            last_link_scan: None,
            last_eager_image_scan: None,
            image_queue: Default::default(),
            image_animations: Default::default(),
            window_load_fired: false,
            document_interactive: false,
            ordered_scripts: VecDeque::new(),
            blocking_styles: Vec::new(),
            defer_scripts: VecDeque::new(),
            dynamic_ordered_scripts: std::collections::BTreeMap::new(),
            scripts_ready: HashMap::new(),
            next_script_seq: 1,
            dom_load_events_fired: false,
            complete_state_announced: false,
            next_dynamic_style_order: 10_000,
            font_set: fonts::FontSet::default(),
            svg_cache: HashMap::new(),
            svg_cache_dark_mode: storage.settings.dark_mode,
            svg_cache_fingerprints: HashMap::new(),
            svg_sprites: Default::default(),
            layout: None,
            js: None,
            session_storage: Default::default(),
            pdf_doc: None,
            interaction: InteractionState::default(),
            hovered_link: None,
            mouse_buttons_mask: 0,
            context_reply: None,
            preferences_request: 0,
            preferences_pending: false,
            pointer: pointer::Pointer::default(),
            press_target: None,
            active_range: None,
            select_popup: None,
            popup_click_consumed: false,
            popup_open_origin: None,
            suppress_char: false,
            edited_field: None,
            inspected_node: None,
            selecting_text: false,
            sel_anchor_page: None,
            sel_rects: Vec::new(),
            selected_text: String::new(),
            scroll_x: 0.0,
            scroll_y: 0.0,
            elem_scroll_x: HashMap::new(),
            elem_scroll_y: HashMap::new(),
            zoom,
            pinned: false,
            muted: false,
            group_id: None,
            viewport_w: viewport_w.max(200.0),
            viewport_h: viewport_h.max(200.0),
            dark_mode,
            reduced_motion,
            language,
            js_enabled,
            search_matches: Vec::new(),
            active_match: None,
            pending_fragment: None,
            needs_style_and_layout: true,
            needs_repaint: true,
            progress_animation_active: false,
            last_paint_animation_time_ms: 0.0,
            video_only_nodes: Vec::new(),
            deferred_tick_work: false,
            gpu_video_overlay_enabled: false,
            promoted_video_node: None,
            paint_epoch: 1,
            retained_scroll_bufs: Vec::new(),
            last_paint_damage: TabPaintDamage::default(),
            scroll_blit_hits: 0,
            last_full_layout_at: None,
            last_full_js_tick_at: None,
            last_js_tick_at: None,
            last_js_tick_cost: std::time::Duration::ZERO,
            layout_deferrable: false,
            pending_passive_wheel: std::collections::VecDeque::new(),
            smooth_wheel_enabled: false,
            smooth_scroll: SmoothWheelAnimator::default(),
            net_waker: None,
            opener: None,
            popup_aliases: Vec::new(),
            popup_alias_origins: HashMap::new(),
            named_opener: None,
            opened_by_script: false,
            last_reported_script_closable: None,
            browsing_group_id: id as u64,
            window_name: None,
            last_reported_window_name: None,
            last_reported_popup_location: None,
            opener_origin: None,
            host_named_windows: Vec::new(),
            last_synced_host_names: Vec::new(),
            last_synced_host_gen: u64::MAX,
            popup_sandbox: None,
            creator_base_url: None,
            creator_origin: None,
            owned_popup_ids: Vec::new(),
            pending_open_tabs: VecDeque::new(),
            pending_popup_ops: VecDeque::new(),
            pending_popup_messages: VecDeque::new(),
            bfcache: Default::default(),
        }
    }

    pub(super) fn record_owned_popup(&mut self, popup_id: u64) {
        if !self.owned_popup_ids.contains(&popup_id) && self.owned_popup_ids.len() < 32 {
            self.owned_popup_ids.push(popup_id);
        }
    }

    pub(super) fn url_allows_open_target(source: &Url, target: &Url) -> bool {
        (target.scheme == "about" && target.opaque.as_deref() == Some("blank"))
            || (matches!(target.scheme.as_str(), "http" | "https")
                && source.allows_navigation_to(target))
    }

    pub(super) fn is_allowed_open_target(&self, target: &Url) -> bool {
        Self::url_allows_open_target(&self.url, target)
    }

    fn build_anchor_open_request(
        &mut self,
        link_node: Option<NodeId>,
        target_url: Url,
        window_name: Option<String>,
        allow_explicit_opener: bool,
    ) -> ferrum_js::OpenTabRequest {
        let initiator_url =
            matches!(self.url.scheme.as_str(), "http" | "https").then(|| self.url.clone());
        let anchor_el = link_node.and_then(|id| self.doc()?.as_element(id));
        let (has_noopener, has_explicit_opener) = anchor_el
            .and_then(|anchor| anchor.get_attr("rel"))
            .map(|v| {
                let mut noopener = false;
                let mut opener = false;
                for token in v.split_ascii_whitespace() {
                    if token.eq_ignore_ascii_case("noopener")
                        || token.eq_ignore_ascii_case("noreferrer")
                    {
                        noopener = true;
                    } else if token.eq_ignore_ascii_case("opener") {
                        opener = true;
                    }
                }
                (noopener, opener)
            })
            .unwrap_or((false, false));
        let referrer_policy = anchor_el
            .and_then(|anchor| {
                if anchor.get_attr("rel").is_some_and(|v| {
                    v.split_ascii_whitespace()
                        .any(|token| token.eq_ignore_ascii_case("noreferrer"))
                }) {
                    Some(ferrum_net::ReferrerPolicy::NoReferrer)
                } else {
                    anchor
                        .get_attr("referrerpolicy")
                        .and_then(ferrum_net::ReferrerPolicy::parse)
                }
            })
            .or(Some(self.http.referrer_policy));
        let eff_window_name = (!has_noopener).then_some(window_name).flatten();
        let needs_opener =
            eff_window_name.is_some() || (allow_explicit_opener && has_explicit_opener && !has_noopener);
        let popup_id = needs_opener.then(|| {
            let id = ferrum_js::alloc_popup_id();
            if let Some(js) = &mut self.js {
                js.register_anchor_popup(id, 0);
            }
            self.record_owned_popup(id);
            id
        });
        let creator_origin = {
            let origin = self.effective_origin();
            (origin != "null").then_some(origin)
        };
        ferrum_js::OpenTabRequest {
            url: target_url,
            initiator_url,
            referrer_policy,
            popup_id,
            window_name: eff_window_name,
            sandbox: self
                .popup_sandbox
                .and_then(ferrum_js::PopupSandbox::inherited_for_popup),
            allow_create: true,
            navigate_if_reused: true,
            creator_base_url: None,
            creator_origin,
            session_storage_snapshot: None,
            seq: ferrum_js::alloc_popup_seq(),
        }
    }

    pub(super) fn drain_js_popup_queues(&mut self, focus_new_tabs: bool) {
        let doc_ref_pol = self.http.referrer_policy;
        let inherited_sb = self
            .popup_sandbox
            .and_then(ferrum_js::PopupSandbox::inherited_for_popup);
        let allows_popup = self.popup_sandbox.is_none_or(|sb| sb.allow_popups);
        let (raw_opens, raw_ops) = {
            let Some(js) = &mut self.js else {
                return;
            };
            (
                std::mem::take(&mut js.pending_open_tabs),
                std::mem::take(&mut js.pending_popup_ops),
            )
        };
        let issuing_gen = self.nav_generation;
        for (seq, mut op) in raw_ops {
            if let ferrum_js::PopupOp::Close(pid) = op {
                self.owned_popup_ids.retain(|&id| id != pid);
            }
            if let ferrum_js::PopupOp::Navigate(_, _, _, _, ref mut rp, _, _) = op {
                rp.get_or_insert(doc_ref_pol);
            }
            let _ = ferrum_js::enqueue_tagged_popup_op(
                &mut self.pending_popup_ops,
                issuing_gen,
                seq,
                op,
                64,
            );
        }
        for (mut req, focus) in raw_opens {
            if !allows_popup {
                if req.window_name.is_none() {
                    continue;
                }
                req.allow_create = false;
            }
            if !self.is_allowed_open_target(&req.url) {
                continue;
            }
            req.referrer_policy.get_or_insert(doc_ref_pol);
            if let Some(sb) = inherited_sb {
                req.sandbox = Some(req.sandbox.map_or(sb, |inner| sb.intersect(inner)));
            }
            if self.pending_open_tabs.len() < 8 {
                if let Some(pid) = req.popup_id {
                    self.record_owned_popup(pid);
                }
                self.pending_open_tabs
                    .push_back((issuing_gen, req, focus_new_tabs || focus));
            }
        }
    }

    pub(super) fn drain_child_popup_queues(&mut self, focus_new_tabs: bool) {
        let mut child_opens = Vec::new();
        let mut child_ops = Vec::new();
        for child in self.frames.child_tabs_mut() {
            if !child.frames.is_visual_mirror {
                child_opens.extend(child.opened_by_page());
                child_ops.extend(child.take_popup_ops());
            }
        }
        let issuing_gen = self.nav_generation;
        let inherited_sb = self
            .popup_sandbox
            .and_then(ferrum_js::PopupSandbox::inherited_for_popup);
        for (_, mut req, child_focus) in child_opens {
            if !self.is_allowed_open_target(&req.url) {
                continue;
            }
            if let Some(sb) = inherited_sb {
                req.sandbox = Some(req.sandbox.map_or(sb, |inner| sb.intersect(inner)));
            }
            if self.pending_open_tabs.len() < 8 {
                self.pending_open_tabs.push_back((
                    issuing_gen,
                    req,
                    child_focus || focus_new_tabs,
                ));
            }
        }
        for (_, seq, op) in child_ops {
            let _ = ferrum_js::enqueue_tagged_popup_op(
                &mut self.pending_popup_ops,
                issuing_gen,
                seq,
                op,
                64,
            );
        }
    }

    pub(super) fn owns_popup_recursive(&self, popup_id: u64) -> bool {
        if self.js.as_ref().is_some_and(|js| js.owns_popup(popup_id))
            || self.owned_popup_ids.contains(&popup_id)
        {
            return true;
        }
        self.frames
            .child_tabs()
            .any(|child| !child.frames.is_visual_mirror && child.owns_popup_recursive(popup_id))
    }

    fn mark_popup_closed_recursive(&mut self, popup_id: u64) {
        self.owned_popup_ids.retain(|&id| id != popup_id);
        if let Some(js) = &mut self.js {
            js.mark_popup_closed(popup_id);
        }
        for child in self.frames.child_tabs_mut() {
            if !child.frames.is_visual_mirror {
                child.mark_popup_closed_recursive(popup_id);
            }
        }
    }

    pub(crate) fn notify_popup_closed(&mut self, expected_nav_gen: u64, popup_id: u64) {
        if let Some(worker) = &self.worker {
            worker.post(worker::Command::PopupClosed(expected_nav_gen, popup_id));
            return;
        }
        if self.nav_generation == expected_nav_gen {
            self.mark_popup_closed_recursive(popup_id);
        }
    }

    fn mark_popup_renamed_recursive(&mut self, popup_id: u64, new_name: &str) {
        if let Some(js) = &mut self.js {
            js.mark_popup_renamed(popup_id, new_name);
        }
        for child in self.frames.child_tabs_mut() {
            if !child.frames.is_visual_mirror {
                child.mark_popup_renamed_recursive(popup_id, new_name);
            }
        }
    }

    pub(crate) fn notify_popup_renamed(
        &mut self,
        expected_nav_gen: u64,
        popup_id: u64,
        new_name: &str,
    ) {
        if let Some(worker) = &self.worker {
            worker.post(worker::Command::PopupRenamed(
                expected_nav_gen,
                popup_id,
                new_name.to_owned(),
            ));
            return;
        }
        if self.nav_generation == expected_nav_gen {
            self.mark_popup_renamed_recursive(popup_id, new_name);
        }
    }

    fn mark_popup_navigated_recursive(&mut self, popup_id: u64, url: &str, origin: &str) {
        if let Some(js) = &mut self.js {
            js.mark_popup_navigated(popup_id, url, origin);
        }
        for child in self.frames.child_tabs_mut() {
            if !child.frames.is_visual_mirror {
                child.mark_popup_navigated_recursive(popup_id, url, origin);
            }
        }
    }

    pub(crate) fn notify_popup_navigated(
        &mut self,
        expected_nav_gen: u64,
        popup_id: u64,
        url: &str,
        origin: &str,
    ) {
        if let Some(worker) = &self.worker {
            worker.post(worker::Command::PopupNavigated(
                expected_nav_gen,
                popup_id,
                url.to_owned(),
                origin.to_owned(),
            ));
            return;
        }
        if self.nav_generation == expected_nav_gen {
            self.mark_popup_navigated_recursive(popup_id, url, origin);
        }
    }

    fn mark_popup_closable_recursive(&mut self, popup_id: u64, closable: bool) {
        if let Some(js) = &mut self.js
            && js.mark_popup_closable(popup_id, closable)
        {
            self.record_owned_popup(popup_id);
        }
        for child in self.frames.child_tabs_mut() {
            if !child.frames.is_visual_mirror {
                child.mark_popup_closable_recursive(popup_id, closable);
            }
        }
    }

    pub(crate) fn notify_popup_closable(
        &mut self,
        expected_nav_gen: u64,
        popup_id: u64,
        closable: bool,
    ) {
        if let Some(worker) = &self.worker {
            worker.post(worker::Command::PopupClosable(
                expected_nav_gen,
                popup_id,
                closable,
            ));
            return;
        }
        if self.nav_generation == expected_nav_gen {
            self.mark_popup_closable_recursive(popup_id, closable);
        }
    }

    fn set_host_named_windows_recursive(&mut self, names: &[(String, bool)]) {
        self.host_named_windows.clear();
        self.host_named_windows.extend(names.iter().cloned());
        if let Some(js) = &mut self.js {
            js.set_host_named_windows(names);
        }
        for child in self.frames.child_tabs_mut() {
            if !child.frames.is_visual_mirror {
                child.set_host_named_windows_recursive(names);
            }
        }
    }

    pub(crate) fn notify_host_named_windows(&mut self, names: Vec<(String, bool)>) {
        if let Some(worker) = &self.worker {
            worker.post(worker::Command::SyncNamedWindows(names));
            return;
        }
        self.set_host_named_windows_recursive(&names);
    }

    pub(crate) fn notify_opener_closed(
        &mut self,
        opener_tab_id: u32,
        opener_nav_gen: u64,
        popup_id: u64,
    ) {
        if self.opener == Some((opener_tab_id, opener_nav_gen, popup_id)) {
            self.opener = None;
        }
        if let Some(worker) = &self.worker {
            worker.post(worker::Command::OpenerClosed(
                opener_tab_id,
                opener_nav_gen,
                popup_id,
            ));
            return;
        }
        if let Some(js) = &mut self.js {
            js.mark_opener_closed(opener_tab_id, opener_nav_gen, popup_id);
        }
    }

    pub(crate) fn deliver_popup_message(
        &mut self,
        mut source: ferrum_js::PopupSource,
        payload: Vec<u8>,
        source_origin: String,
        target_origin: String,
    ) {
        if let Some(worker) = &self.worker {
            worker.post(worker::Command::DeliverPopupMessage(
                source,
                payload,
                source_origin,
                target_origin,
            ));
            return;
        }
        if let ferrum_js::PopupSource::Popup(popup_id, _) = source
            && !self.js.as_ref().is_some_and(|js| js.owns_popup(popup_id))
            && !self.owned_popup_ids.contains(&popup_id)
        {
            for child in self.frames.child_tabs_mut() {
                if !child.frames.is_visual_mirror && child.owns_popup_recursive(popup_id) {
                    child.deliver_popup_message(source, payload, source_origin, target_origin);
                    self.needs_repaint = true;
                    return;
                }
            }
            return;
        }
        if self.doc_committed_gen == Some(self.nav_generation)
            && let Some(js) = &mut self.js
        {
            if let ferrum_js::PopupSource::Popup(popup_id, _) = source
                && !js.owns_popup(popup_id)
                && self.owned_popup_ids.contains(&popup_id)
            {
                source = ferrum_js::PopupSource::ReboundPopup(popup_id);
            }
            if js.deliver_popup_message(source, &payload, source_origin, &target_origin) {
                if js.dom_mutated {
                    self.needs_style_and_layout = true;
                }
                self.needs_repaint = true;
            }
        } else if self.pending_popup_messages.len() < 16 {
            self.pending_popup_messages
                .push_back((source, payload, source_origin, target_origin));
        }
    }

    fn flush_pending_popup_messages(&mut self) {
        if self.doc_committed_gen != Some(self.nav_generation)
            || self.js.is_none()
            || self.pending_popup_messages.is_empty()
        {
            return;
        }
        let queued = std::mem::take(&mut self.pending_popup_messages);
        if let Some(js) = &mut self.js {
            for (mut source, payload, source_origin, target_origin) in queued {
                if let ferrum_js::PopupSource::Popup(popup_id, _) = source
                    && !js.owns_popup(popup_id)
                    && self.owned_popup_ids.contains(&popup_id)
                {
                    source = ferrum_js::PopupSource::ReboundPopup(popup_id);
                }
                if js.deliver_popup_message(source, &payload, source_origin, &target_origin) {
                    if js.dom_mutated {
                        self.needs_style_and_layout = true;
                    }
                    self.needs_repaint = true;
                }
            }
        }
    }

    pub(super) fn set_net_waker(&mut self, waker: Arc<dyn Fn() + Send + Sync>) {
        if let Some(js) = &mut self.js {
            js.set_net_waker(Arc::clone(&waker));
        }
        for child in self.frames.child_tabs_mut() {
            child.set_net_waker(Arc::clone(&waker));
        }
        self.net_waker = Some(waker);
    }

    fn scan_key(&self, js: &JsRuntime) -> ScanKey {
        ScanKey {
            epoch: js.doc.epoch.get(),
            layout_generation: js.doc.layout_generation,
            viewport_w: self.viewport_w.to_bits(),
            viewport_h: self.viewport_h.to_bits(),
            zoom: self.zoom.to_bits(),
            dark_mode: self.dark_mode,
            reduced_motion: js.reduced_motion,
            js_enabled: self.js_enabled,
        }
    }

    /// Invalidates both whole-DOM discovery caches. The keys already cover all
    /// inputs, so resets only make an immediate rescan explicit at lifecycle
    /// boundaries (navigation, viewport/zoom, theme and motion switches).
    fn reset_scan_caches(&mut self) {
        self.last_link_scan = None;
        self.last_eager_image_scan = None;
    }

    fn scan_eager_images(&mut self) {
        let Some(key) = self.js.as_ref().map(|js| self.scan_key(js)) else {
            return;
        };
        let media_changed = self.last_eager_image_scan.is_none_or(|prev| {
            prev.epoch != key.epoch
                || prev.viewport_w != key.viewport_w
                || prev.viewport_h != key.viewport_h
                || prev.zoom != key.zoom
                || prev.dark_mode != key.dark_mode
                || prev.reduced_motion != key.reduced_motion
                || prev.js_enabled != key.js_enabled
        });
        let mut new_imgs = {
            let Some(js) = self.js.as_mut() else {
                return;
            };
            // The arena hands over only `<img>` elements that were created,
            // connected, or had source-affecting attributes changed since the
            // last drain (full `NodeId`s, so a reused slot arrives with its new
            // generation). A whole-arena pass is only the safety net for a
            // bounded-queue overflow and for media-input changes below.
            let (pending, overflow) = js.doc.take_pending_images();
            let root = js.doc.root();
            let mut imgs: Vec<NodeId> = pending
                .into_iter()
                .filter(|&nid| js.doc.composed_root(nid) == root)
                .collect();
            if overflow {
                for node in &js.doc.nodes {
                    let nid = node.id;
                    if js.doc.as_element(nid).is_some_and(|el| el.tag_name == "img")
                        && js.doc.composed_root(nid) == root
                    {
                        imgs.push(nid);
                    }
                }
            }
            // Attribute-driven changes from script (`image_attr_changed`) are
            // merged here, before deduplication, so the same node is selected
            // once per drain instead of twice through `select_images`.
            imgs.extend(js.changed_images());
            // Theme, reduced-motion, viewport, scripting mode and document
            // epoch changes select `<picture><source media>` / `srcset`
            // sources without touching the DOM. Re-run discovery for every
            // connected image when they change; pure DOM mutations are already
            // covered by the incremental queue above.
            if media_changed {
                for node in &js.doc.nodes {
                    let nid = node.id;
                    if js.doc.as_element(nid).is_some_and(|el| el.tag_name == "img")
                        && js.doc.composed_root(nid) == root
                    {
                        imgs.push(nid);
                    }
                }
            }
            imgs
        };
        self.last_eager_image_scan = Some(key);
        if new_imgs.is_empty() {
            return;
        }
        new_imgs.sort_unstable();
        new_imgs.dedup();
        self.select_images(new_imgs);
    }

    fn inject_extensions_for_run_at(
        js: &mut JsRuntime,
        url: &Url,
        is_subframe: bool,
        run_at: crate::extensions::RunAt,
    ) {
        let ext_dir = std::path::Path::new("browser_data/extensions");
        let us_dir = std::path::Path::new("browser_data/userscripts");
        if !ext_dir.is_dir() && !us_dir.is_dir() {
            return;
        }
        let page_url = url.to_string();
        if ext_dir.is_dir() {
            let _ = js.eval_script_with_url(
                "globalThis.__ferrumExtHasTabHost = true;",
                Some("ferrum-extension://host-bridge"),
            );
            let mgr = crate::extensions::ExtensionManager::load_from_dir(ext_dir);
            for payload in mgr.collect_scripts_for_url(&page_url, run_at, is_subframe) {
                for css in payload.css {
                    let inject = format!(
                        "(function(){{const s=document.createElement('style');s.textContent={};(document.head||document.documentElement).appendChild(s);}})();",
                        crate::extensions::js_str(&css)
                    );
                    let _ = js.eval_script_with_url(
                        &inject,
                        Some(&format!("ferrum-extension://{}/style.css", payload.extension_id)),
                    );
                }
                for code in payload.js {
                    let _ = js.eval_script_with_url(
                        &code,
                        Some(&format!("ferrum-extension://{}/content.js", payload.extension_id)),
                    );
                }
            }
        }
        if us_dir.is_dir() {
            let mgr = crate::extensions::UserscriptManager::load_from_dir(us_dir);
            for (id, code) in mgr.collect_for_url(&page_url, run_at, is_subframe) {
                let _ = js.eval_script_with_url(
                    &code,
                    Some(&format!("ferrum-userscript://{id}.user.js")),
                );
            }
        }
    }

    /// Drains validated `http(s)` tab-create/update requests queued by MV3
    /// content scripts (`chrome.tabs.create` / `chrome.tabs.update`).
    pub fn drain_extension_tab_actions(&mut self) -> Vec<(String, String)> {
        let Some(js) = &mut self.js else {
            return Vec::new();
        };
        let Ok(raw) = js.eval_script_with_url(
            "(function(){ const q = globalThis.__ferrumExtTabQueue; if (!Array.isArray(q) || !q.length) return ''; globalThis.__ferrumExtTabQueue = []; return q.map(x => x.kind + '\\t' + x.url).join('\\n'); })()",
            Some("ferrum-extension://host-drain"),
        ) else {
            return Vec::new();
        };
        let text = js.format_console_val(&raw, 0);
        text.lines()
            .filter_map(|line| line.split_once('\t').map(|(k, u)| (k.to_owned(), u.to_owned())))
            .collect()
    }

    pub fn extract_password_prompt_for_form(
        &self,
        form_node: NodeId,
        storage: &BrowserStorage,
    ) -> Option<crate::storage::passwords::PasswordPrompt> {
        if storage.incognito {
            return None;
        }
        let doc = self.doc()?;
        crate::storage::passwords::extract_submitted_credential(
            doc,
            form_node,
            &self.url,
            &storage.passwords,
        )
    }

    pub fn autofill_saved_credentials(
        &mut self,
        storage: &BrowserStorage,
        selected_username: Option<&str>,
    ) -> crate::storage::passwords::AutofillResult {
        if storage.incognito {
            return crate::storage::passwords::AutofillResult::NoCredentials;
        }
        let Some(js) = &mut self.js else {
            return crate::storage::passwords::AutofillResult::NoLoginForm;
        };
        let res = crate::storage::passwords::autofill_login_form(
            &mut js.doc,
            &self.url,
            &storage.passwords,
            selected_username,
        );
        if matches!(res, crate::storage::passwords::AutofillResult::Filled { .. }) {
            self.needs_style_and_layout = true;
            self.needs_repaint = true;
        }
        res
    }

    pub fn doc(&self) -> Option<&Document> {
        self.js.as_ref().map(|j| &j.doc)
    }

    /// Silences or restores audio output for this tab without mutating JS `el.muted`.
    pub fn set_audio_muted(&mut self, muted: bool) {
        self.muted = muted;
        if let Some(worker) = &mut self.worker {
            worker.set_audio_muted(muted);
            return;
        }
        if let Some(js) = &mut self.js {
            js.set_tab_muted(muted);
        }
    }

    /// Computes the live accessibility snapshot for OS screen readers (Windows UIA).
    pub fn a11y_snapshot(
        &self,
        viewport_origin: (f32, f32),
    ) -> Option<ferrum_platform::uia::UiaSnapshot> {
        let doc = self.doc()?;
        let layout = self.layout.as_deref()?;
        let tree = ferrum_layout::a11y::build_a11y_tree(doc, layout, self.interaction.focused);
        Some(tree.to_uia_snapshot(
            viewport_origin,
            (self.scroll_x, self.scroll_y),
            self.zoom,
            self.nav_generation,
        ))
    }

    /// Returns misspelled word metadata and up to 5 replacement suggestions at the
    /// caret of the given or focused editable control (`<input>`/`<textarea>`).
    pub fn spellcheck_context_at(
        &self,
        node: Option<NodeId>,
    ) -> Option<(NodeId, usize, usize, String, Vec<String>)> {
        let doc = self.doc()?;
        let nid = node.or(self.interaction.focused)?;
        let el = doc.as_element(nid)?;
        if !el.can_edit() || !ferrum_layout::spellcheck::should_spellcheck(doc, nid, el) {
            return None;
        }
        let caret = el.selection_ends().1;
        let span = ferrum_layout::spellcheck::global_misspelled_at(&el.input_value, caret)?;
        let suggestions = ferrum_layout::spellcheck::global_suggest(&span.word, 5);
        Some((nid, span.start, span.end, span.word, suggestions))
    }

    /// Replaces a misspelled UTF-8 byte range inside an editable control's value.
    pub fn apply_spell_replacement(
        &mut self,
        node: NodeId,
        start: usize,
        end: usize,
        replacement: &str,
    ) -> bool {
        let Some(js) = &mut self.js else {
            return false;
        };
        let Some(el) = js.doc.as_element_mut(node) else {
            return false;
        };
        if !el.can_edit()
            || start > end
            || end > el.input_value.len()
            || !el.input_value.is_char_boundary(start)
            || !el.input_value.is_char_boundary(end)
        {
            return false;
        }
        el.input_value.replace_range(start..end, replacement);
        let new_caret = start + replacement.len();
        el.selection = Some((new_caret, new_caret));
        el.dirty_value = true;
        el.user_edited = true;
        self.needs_style_and_layout = true;
        self.needs_repaint = true;
        true
    }

    #[inline]
    fn bump_paint_epoch(&mut self) {
        self.paint_epoch = self.paint_epoch.wrapping_add(1).max(1);
        self.retained_scroll_bufs.clear();
    }

    fn focused_control_hash(&self) -> u64 {
        let Some(fid) = self.interaction.focused else {
            return 0;
        };
        let Some(el) = self.js.as_ref().and_then(|js| js.doc.as_element(fid)) else {
            return fid.0 as u64;
        };
        let mut h = (fid.0 as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h ^= el.attribute_generation.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h ^= (u64::from(el.checked) << 1)
            | (u64::from(el.selected) << 2)
            | (u64::from(el.disabled) << 3)
            | (u64::from(el.bad_input) << 4)
            | (u64::from(el.input_segment) << 8);
        for &field in &el.segment_fields {
            h = h.wrapping_mul(0x1000_0000_01B3) ^ u64::from(field);
        }
        if let Some((a, b)) = el.selection {
            h ^= ((a as u64) << 17) ^ (b as u64);
        }
        for &b in el.input_value.as_bytes() {
            h = h.wrapping_mul(0x1000_0000_01B3) ^ u64::from(b);
        }
        h
    }

    #[inline]
    fn can_defer_hydration_layout(&self) -> bool {
        self.layout_deferrable
            && self.layout.is_some()
            && self.has_playing_media()
            && self
                .last_full_layout_at
                .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(90))
    }

    pub(super) fn set_gpu_video_overlay_enabled(&mut self, enabled: bool) {
        if self.gpu_video_overlay_enabled == enabled {
            return;
        }
        self.gpu_video_overlay_enabled = enabled;
        if let Some(js) = &mut self.js {
            js.set_gpu_video_overlay(enabled);
        }
        self.bump_paint_epoch();
        self.video_only_nodes.clear();
        self.needs_repaint = true;
    }

    fn resolve_gpu_video_overlay(&self, vp_rect: Rect) -> Option<(NodeId, ActiveVideoOverlay)> {
        if !self.gpu_video_overlay_enabled {
            return None;
        }
        let (Some(js), Some(layout)) = (&self.js, &self.layout) else {
            return None;
        };
        let candidates = js.active_video_nv12_nodes();
        if candidates.is_empty() {
            return None;
        }
        let mut found: Option<(NodeId, ActiveVideoOverlay)> = None;
        for (nid, frame) in candidates {
            if let Some(el) = js.doc.as_element(nid)
                && let Some(poster_key) = el.get_attr("poster")
                && self.images.contains_key(poster_key)
                && let Some(surf) = js.doc.media_surfaces.get(&nid)
                && !surf.playing
                && surf.time == 0.0
            {
                continue;
            }
            if let Some((dst_rect, clip_rect)) = layout.video_overlay_geometry(
                nid,
                (frame.width, frame.height),
                vp_rect,
                self.scroll_x,
                self.scroll_y,
                self.zoom,
                Some(&ScrollAxes { x: &self.elem_scroll_x, y: &self.elem_scroll_y }),
            ) {
                if found.is_some() {
                    // Multiple simultaneous visible videos: fall back cleanly to CPU RGBA.
                    return None;
                }
                found = Some((
                    nid,
                    ActiveVideoOverlay {
                        dst_rect,
                        clip_rect,
                        frame,
                    },
                ));
            }
        }
        found
    }

    pub(super) fn active_gpu_video_overlay(&self, vp_rect: Rect) -> Option<ActiveVideoOverlay> {
        self.resolve_gpu_video_overlay(vp_rect).map(|(_, ov)| ov)
    }

    pub(super) fn is_video_overlay_only_update(&self) -> bool {
        if !self.gpu_video_overlay_enabled
            || self.video_only_nodes.is_empty()
            || self.hover_style_dirty
            || (self.needs_style_and_layout && !self.can_defer_hydration_layout())
        {
            return false;
        }
        if self.js.as_ref().is_some_and(|js| js.animation_changed()) {
            return false;
        }
        let Some(promoted) = self.promoted_video_node else {
            return false;
        };
        if self.video_only_nodes.len() != 1 || self.video_only_nodes[0] != promoted {
            return false;
        }
        self.js
            .as_ref()
            .and_then(|js| js.doc.media_surfaces.get(&promoted))
            .is_some_and(|s| s.gpu_overlay && s.rgba.is_none())
    }

    /// A typed HTTPS URL or a local error document is not a TLS connection.
    pub fn has_verified_connection(&self) -> bool {
        self.url.is_https() && self.tls_info.is_some() && self.http_version.is_some()
    }

    pub fn is_loading(&self) -> bool {
        self.pending_requests > 0
            || !self.image_queue.before_paint.is_empty()
            || self.pending_link_events.iter().any(|(_, _, k)| k.is_none())
            || !self.dynamic_ordered_scripts.is_empty()
            || self.js.as_ref().is_some_and(|rt| {
                rt.frames.waiting > 0
                    || rt.has_pending_image_events()
                    || rt.has_pending_iframe_nav()
                    || rt.modules_pending()
                    || (self.js_enabled && !rt.pending_scripts.is_empty())
            })
    }

    pub(super) fn has_playing_media(&self) -> bool {
        self.js.as_ref().is_some_and(|js| js.has_playing_media())
    }

    pub(super) fn has_pending_js_requests(&self) -> bool {
        self.js.as_ref().is_some_and(JsRuntime::has_pending_requests)
            || self.frames.child_tabs().any(Tab::has_pending_js_requests)
    }

    pub(super) fn next_js_timer_delay(&self) -> Option<std::time::Duration> {
        let own = self.js.as_ref().and_then(JsRuntime::next_timer_delay);
        self.frames
            .child_tabs()
            .filter_map(Tab::next_js_timer_delay)
            .fold(own, |acc, d| Some(acc.map_or(d, |a| a.min(d))))
    }

    pub(crate) fn has_progress_animation(&self) -> bool {
        self.progress_animation_active
    }

    fn visible_indeterminate_progress(&self) -> bool {
        let (Some(js), Some(layout)) = (&self.js, &self.layout) else {
            return false;
        };
        let scale = self.zoom.max(0.1);
        let sx = self.scroll_x / scale;
        let sy = self.scroll_y / scale;
        let offsets = ScrollAxes {
            x: &self.elem_scroll_x,
            y: &self.elem_scroll_y,
        };
        js.doc.nodes.iter().any(|node| {
            let is_indeterminate = match &node.kind {
                ferrum_html::NodeKind::Element(el) => {
                    el.tag_name == "progress" && el.get_attr("value").is_none()
                }
                _ => false,
            };
            if !is_indeterminate {
                return false;
            }
            let Some(&bounds) = layout.node_bounds.get(&node.id) else {
                return false;
            };
            if bounds.width <= 0.5 || bounds.height <= 0.5 {
                return false;
            }
            if !self
                .styles
                .get(&node.id)
                .is_some_and(ferrum_layout::indeterminate_progress_paints_animation)
            {
                return false;
            }
            let mut ancestor = node.parent;
            while let Some(pid) = ancestor {
                if self
                    .styles
                    .get(&pid)
                    .is_some_and(|st| st.opacity <= 0.0)
                {
                    return false;
                }
                ancestor = js.doc.nodes[pid.0].parent;
            }
            if let Some(vr) = layout.node_viewport_rect(node.id, sx, sy, Some(&offsets)) {
                vr.width > 0.5
                    && vr.height > 0.5
                    && vr.right() > 0.0
                    && vr.x < layout.viewport_width
                    && vr.bottom() > 0.0
                    && vr.y < layout.viewport_height
            } else {
                // Element has layout bounds inside a CSS filter layer; keep animating conservatively.
                true
            }
        })
    }

    fn refresh_progress_animation(&mut self) {
        let active = self.page_visible && self.visible_indeterminate_progress();
        self.progress_animation_active = active;
        if active {
            self.needs_repaint = true;
        }
    }

    pub(super) fn has_fast_active_work(&self) -> bool {
        const IMMINENT_TIMER_WINDOW: std::time::Duration = std::time::Duration::from_millis(120);
        self.is_loading()
            || self.pending_preload_requests > 0
            || self.queue.holding()
            || self.font_set.has_coalesced_ready()
            || !self.pending_passive_wheel.is_empty()
            || (self.page_visible && self.smooth_scroll.is_active())
            || (self.page_visible && self.progress_animation_active)
            || !self.pending_link_events.is_empty()
            || self.deferred_tick_work
            || (self.page_visible
                && (self.pointer.has_pending_retest() || self.wheel_retest_after.is_some()))
            || !self.ordered_scripts.is_empty()
            || !self.defer_scripts.is_empty()
            || !self.dynamic_ordered_scripts.is_empty()
            || self.js.as_ref().is_some_and(|js| {
                js.has_pending_requests() || js.has_fast_active_work(IMMINENT_TIMER_WINDOW)
            })
            || self.frames.child_tabs().any(Tab::has_fast_active_work)
    }

    pub fn has_active_image_animations(&self) -> bool {
        if !self.page_visible {
            return false;
        }
        self.has_active_image_animations_inner()
    }

    fn has_active_image_animations_inner(&self) -> bool {
        self.image_animations.has_active()
            || self
                .frames
                .child_tabs()
                .filter(|c| !c.frames.denied)
                .any(Tab::has_active_image_animations_inner)
    }

    pub fn next_image_animation_deadline(&self) -> Option<std::time::Instant> {
        if !self.page_visible {
            return None;
        }
        self.next_image_animation_deadline_inner()
    }

    fn next_image_animation_deadline_inner(&self) -> Option<std::time::Instant> {
        let own = self.image_animations.next_deadline();
        self.frames
            .child_tabs()
            .filter(|c| !c.frames.denied)
            .filter_map(Tab::next_image_animation_deadline_inner)
            .fold(own, |acc, d| Some(acc.map_or(d, |a| a.min(d))))
    }

    pub(super) fn has_active_work(&self) -> bool {
        self.has_fast_active_work() || self.has_active_image_animations()
    }

    pub fn can_go_back(&self) -> bool {
        if let Some(w) = &self.worker {return w.back;}
        self.history_idx > 0
    }

    pub fn can_go_forward(&self) -> bool {
        if let Some(w) = &self.worker {return w.forward;}
        self.history_idx + 1 < self.history.len()
    }

    pub fn go_back(&mut self, storage: &mut BrowserStorage) {
        if let Some(w) = &mut self.worker {
            if !w.back {
                return;
            }
            if w.back_same_doc {
                w.post(Command::Back);
            } else {
                w.navigate(Command::Back);
            }
            return;
        }
        self.step_history(-1, storage);
    }

    pub fn go_forward(&mut self, storage: &mut BrowserStorage) {
        if let Some(w) = &mut self.worker {
            if !w.forward {
                return;
            }
            if w.forward_same_doc {
                w.post(Command::Forward);
            } else {
                w.navigate(Command::Forward);
            }
            return;
        }
        self.step_history(1, storage);
    }

    fn current_blank_creator(&self) -> Option<BlankCreator> {
        let is_blank =
            self.url.scheme == "about" && self.url.opaque.as_deref() == Some("blank");
        if is_blank
            && self.popup_sandbox.is_none_or(|sb| sb.allow_same_origin)
            && (self.creator_base_url.is_some() || self.creator_origin.is_some())
        {
            Some(BlankCreator {
                base_url: self.creator_base_url.clone(),
                origin: self.creator_origin.clone(),
            })
        } else {
            None
        }
    }

    pub fn reload(&mut self, storage: &mut BrowserStorage) {
        self.clear_page_cache();
        let mut req = HttpRequest::get(self.url.clone());
        // An ordinary reload must revalidate a stored response instead of
        // showing a fresh cache copy without asking the server.
        req.cache_mode = ferrum_net::CacheMode::NoCache;
        let blank_creator = self.current_blank_creator();
        self.send_request_with_blank_creator(req, false, blank_creator, storage);
    }

    pub fn reload_bypass_cache(&mut self, storage: &mut BrowserStorage) {
        self.clear_page_cache();
        let mut req = HttpRequest::get(self.url.clone());
        req.cache_mode = ferrum_net::CacheMode::Reload;
        req.bypass_cache = true;
        let blank_creator = self.current_blank_creator();
        self.send_request_with_blank_creator(req, false, blank_creator, storage);
    }

    pub fn stop_loading(&mut self) {
        if let Some(w) = &mut self.worker {
            w.stop();
            self.pending_requests = 0;
            self.pending_preload_requests = 0;
            self.needs_repaint = true;
            return;
        }
        self.fetch_generation = self.fetch_generation.wrapping_add(1);
        self.pending_requests = 0;
        self.pending_css_requests = 0;
        self.pending_preload_requests = 0;
        self.active_downloads = 0;
        self.loading = Arc::new(());
        self.queue.clear();
        self.cancel_active_net_logs();
        self.blocking_styles.clear();
        self.ordered_scripts.clear();
        self.defer_scripts.clear();
        self.dynamic_ordered_scripts.clear();
        self.scripts_ready.clear();
        self.deferred_media_css.clear();
        self.static_parser_barriers.clear();
        self.parser_barriers_done = 0;
        self.pending_barrier_completion = false;
        self.in_flight_preloads.clear();
        self.preload_consumers.clear();
        self.pending_link_events.clear();
        self.stop_image_loading();
        let was_complete = self.window_load_fired;
        self.document_interactive = true;
        self.dom_load_events_fired = true;
        self.complete_state_announced = true;
        self.pending_async_scripts.clear();
        self.window_load_fired = true;
        self.frames.stop_loading(self.js.as_mut());
        if let Some(js) = &mut self.js {
            js.pending_scripts.clear();
            js.cancel_deferred_media();
            js.stop_modules();
            js.cancel_all_requests_for_stop();
            js.frames.waiting = 0;
            // Drop incremental image work queued before Stop; the document is
            // settled and must not select stale nodes on a later layout pass.
            let _ = js.doc.take_pending_images();
            let _ = js.changed_images();
            if !was_complete {
                js.set_ready_state("complete");
            }
        }
        self.drain_js_transfers();
        self.bump_net_ledger();
        self.needs_repaint = true;
    }

    pub fn cancel_pointer_drag(&mut self) {
        if let Some(w) = &self.worker {
            w.post(Command::CancelDrag);
            return;
        }
        if let Some(id) = self.frames.pressed.take()
            && self.frames.has_child(id)
        {
            self.child(id).cancel_pointer_drag();
        }
        self.selecting_text = false;
        self.press_target = None;
        self.active_range = None;
        self.popup_click_consumed = false;
        self.popup_open_origin = None;
        self.mouse_buttons_mask = 0;
        self.pointer.suppress_mouse = false;
        self.frames.mirror_press = None;
        self.frames.mirror_press_remote = None;
        self.frames.mirror_pointer.suppress_mouse = false;
        self.set_mirror_active_node(None);
        if let Some(js) = &mut self.js {
            let init = DomEventInit {
                event_type: String::from("pointercancel"),
                bubbles: true,
                cancelable: false,
                pointer_id: Some(1),
                ..Default::default()
            };
            let captured = js.process_pending_pointer_capture(1, &init);
            // Pointer is no longer in the active-buttons state during cancel/capture-loss callbacks.
            js.set_pointer_active(1, true, false);
            if let Some(cap) = captured {
                let cap_realm = js.pointer_capture_realm(1).map_or(0, |(r, _)| r);
                if cap_realm == 0 {
                    dispatch_dom_event(js, Some(cap), init.clone());
                } else if let Some(prev) = js.enter_active_realm(cap_realm) {
                    dispatch_dom_event(js, Some(cap), init.clone());
                    js.doc.mark_dirty();
                    js.leave_realm(prev);
                }
                js.implicit_release_pointer_capture(1, &init);
            }
            js.set_pointer_active(1, false, false);
        }
        self.set_active_node(None);
    }

    pub fn clear_selection(&mut self) {
        if let Some(w) = &self.worker {
            w.post(Command::ClearSelection);
            return;
        }
        self.selecting_text = false;
        self.sel_anchor_page = None;
        if !self.sel_rects.is_empty() || !self.selected_text.is_empty() {
            self.sel_rects.clear();
            self.selected_text.clear();
            self.needs_repaint = true;
        }
        self.clear_mirror_selections();
    }

    pub(crate) fn selected_text_str(&self) -> &str {
        if !self.selected_text.is_empty() {
            return self.selected_text.as_str();
        }
        self.mirror_selected_text().unwrap_or("")
    }

    pub fn active_selected_text(&self) -> &str {
        self.selected_text_str()
    }

    pub fn active_selection_rect_count(&self) -> usize {
        if !self.sel_rects.is_empty() {
            return self.sel_rects.len();
        }
        self.mirror_selection_rect_count()
    }

    pub fn copy_selected_text(&self) -> bool {
        if let Some(w) = &self.worker {
            w.post(Command::Copy);
            return w.selected;
        }
        let text = self.selected_text_str();
        if !text.is_empty() {
            set_clipboard(&self.http, text)
        } else {
            false
        }
    }

    pub fn navigate(&mut self, url: Url, push_history: bool, storage: &mut BrowserStorage) {
        self.send_request(HttpRequest::get(url), push_history, storage);
    }

    pub fn send_request(
        &mut self,
        req: HttpRequest,
        push_history: bool,
        storage: &mut BrowserStorage,
    ) {
        self.send_request_with_blank_creator(req, push_history, None, storage);
    }

    pub(crate) fn send_request_with_blank_creator(
        &mut self,
        req: HttpRequest,
        push_history: bool,
        blank_creator: Option<BlankCreator>,
        storage: &mut BrowserStorage,
    ) {
        let is_blank = req.url.scheme == "about" && req.url.opaque.as_deref() == Some("blank");
        let effective_blank =
            if is_blank && self.popup_sandbox.is_none_or(|sb| sb.allow_same_origin) {
                blank_creator
            } else {
                None
            };
        if let Some(ref creator) = effective_blank {
            self.creator_base_url = creator.base_url.clone();
            self.creator_origin = creator.origin.clone();
        } else {
            self.creator_base_url = None;
            self.creator_origin = None;
        }
        if self.worker.is_some() {
            return self.remote_request(req, push_history, effective_blank, storage);
        }
        self.send_navigation(req, push_history, storage, false);
    }

    pub(super) fn send_navigation_with_blank_creator(
        &mut self,
        req: HttpRequest,
        push_history: bool,
        blank_creator: Option<BlankCreator>,
        storage: &mut BrowserStorage,
        from_history: bool,
    ) {
        let is_blank = req.url.scheme == "about" && req.url.opaque.as_deref() == Some("blank");
        let opaque_ctx = self.frames.context.as_ref().is_some_and(|c| c.opaque);
        if is_blank
            && !opaque_ctx
            && self.popup_sandbox.is_none_or(|sb| sb.allow_same_origin)
            && let Some(creator) = blank_creator
        {
            self.creator_base_url = creator.base_url;
            self.creator_origin = creator.origin;
        } else {
            self.creator_base_url = None;
            self.creator_origin = None;
        }
        self.send_navigation(req, push_history, storage, from_history);
    }

    fn send_navigation(
        &mut self,
        mut req: HttpRequest,
        push_history: bool,
        storage: &mut BrowserStorage,
        from_history: bool,
    ) {
        if !from_history { self.apply_history_changes(); }
        // Capture the current browsing-context name and mirror it into the
        // history entry before the outgoing document is replaced.
        self.capture_window_name_from_js();
        let url = req.url.clone();

        // `javascript:...` URL execution (blocked if CSP forbids inline scripts)
        let is_about_blank =
            url.scheme == "about" && url.opaque.as_deref() == Some("blank");
        if !is_about_blank
            && req
                .initiator_url
                .as_ref()
                .is_some_and(|from| !from.allows_navigation_to(&url))
        {
            return;
        }
        if url.scheme == "javascript" {
            if !self.js_enabled {
                return;
            }
            if let Some(csp) = &self.csp
                && !csp.allows_inline_script()
            {
                return;
            }
            if let Some(code) = &url.opaque
                && let Some(js) = &mut self.js
            {
                js.eval_javascript_url(code);
                self.needs_style_and_layout = true;
                self.needs_repaint = true;
            }
            return;
        }

        if let Some(context) = &self.frames.context {
            if !is_about_blank && !context.policy.allows(&url) {
                return;
            }
            req.embedding = Some(context.policy.clone());
            req.is_top_level_nav = false;
        }

        // Same-document `#fragment` jump
        if req.method == "GET"
            && !req.bypass_cache
            && url.scheme == self.url.scheme
            && url.host == self.url.host
            && url.port == self.url.port
            && url.path == self.url.path
            && url.query == self.url.query
            && url.opaque == self.url.opaque
            && !from_history
            && (url.fragment.is_some() || self.url.fragment.is_some())
            && (push_history || self.url != url)
            && self.js.is_some()
        {
            self.fragment_entry(url, push_history);
            return;
        }

        #[cfg(windows)]
        if self.frames.context.is_none()
            && self
                .http
                .renderer
                .as_ref()
                .is_some_and(|renderer| renderer.document != 0)
        {
            // A script-initiated cross-document navigation inside a process
            // renderer replaces the child process on handoff. Notify the
            // current document that this unload is not persisted before the
            // host kills its process. Address-bar navigation and reload are
            // intercepted by the host and replace the child without this
            // event (documented limitation in `tab::bfcache`).
            self.emit_pagehide(false);
        }

        #[cfg(windows)]
        if self.frames.context.is_none() && let Some(renderer) = &self.http.renderer {
            if renderer.document != 0 {
                req.referrer_policy.get_or_insert(self.http.referrer_policy);
                let begin = worker::process::Begin {
                    request: req,
                    push: push_history,
                    window_name: self.window_name.clone(),
                    blank_creator: is_about_blank.then(|| BlankCreator {
                        base_url: self.creator_base_url.clone(),
                        origin: self.creator_origin.clone(),
                    }),
                };
                let _ = renderer.peer.request::<bool>(ferrum_platform::ipc::Service::Begin, &begin);
                return;
            }
            self.http.set_document_id(self.nav_generation.wrapping_add(1));
        }

        self.navigation_method = req.method.clone();
        self.navigation_no_store = false;
        if !from_history { self.save_history_scroll(); }

        if !from_history {
            let entry_document = self
                .entries
                .get(self.history_idx)
                .map_or(self.nav_generation, |entry| entry.document);
            let same_url = self.history.get(self.history_idx) == Some(&url);
            // Reload / hard reload (including commands forwarded to the
            // worker-thread renderer) drops the whole tab page cache.
            if same_url
                && (req.cache_mode != ferrum_net::CacheMode::Default || req.bypass_cache)
            {
                self.clear_page_cache();
            }
            let can_park = !self.frames.is_visual_mirror
                && self.frames.context.is_none()
                && self.js.is_some()
                && req.method == "GET"
                && !req.bypass_cache
                && req.cache_mode == ferrum_net::CacheMode::Default
                && push_history
                && !same_url;
            if !(can_park && self.park_current_page()) {
                self.discard_cached_document(entry_document);
                if self.nav_generation != entry_document {
                    self.discard_cached_document(self.nav_generation);
                }
            }
        }

        // Normal (non-cached) document replacement notifies the outgoing
        // document with pagehide(persisted=false). A parked document already
        // received pagehide(true) and its JS runtime is gone.
        if self.js.is_some() {
            self.emit_pagehide(false);
        }
        storage.flush_local_storage();
        self.pagehide_emitted_gen = None;
        self.restored_from_bfcache = false;

        self.nav_generation = self.allocate_nav_generation();
        self.doc_committed_gen = None;
        self.synced_parent_doc_gen = None;
        if !self.frames.is_visual_mirror
            && let Some(ctx) = &self.frames.context
            && let Some(parent_cell) = self.frames.parent.upgrade()
            && let Ok(mut outer) = parent_cell.try_borrow_mut()
        {
            ferrum_js::frames::set_document(&mut outer, ctx.frame_id, None);
        }
        self.fetch_generation = self.fetch_generation.wrapping_add(1);
        self.pending_requests = 0;
        self.pending_css_requests = 0;
        self.pending_preload_requests = 0;
        self.active_downloads = 0;
        self.loading = Arc::new(());
        self.queue.clear();
        self.blocking_styles.clear();
        self.ordered_scripts.clear();
        self.defer_scripts.clear();
        self.dynamic_ordered_scripts.clear();
        self.scripts_ready.clear();
        self.next_script_seq = 1;
        // A previous document must not run timers or queue another navigation
        // while the next response is in flight. Preserve the browsing-context
        // `window.name` before dropping the outgoing runtime so same-origin
        // navigations keep the current name (WHATWG HTML §7.3.1).
        if !self.frames.is_visual_mirror
            && let Some(rt) = self.js.as_ref()
            && let Some(ctx) = self.frames.context.as_mut()
        {
            ctx.frame_name = ferrum_js::frames::window_name(rt);
        }
        if self.preserve_net_log {
            self.preserve_outgoing_runtime_net_logs(0);
        }
        self.retire_all_children_telemetry();
        self.retained_child_long_tasks.clear();
        if self.frames.context.is_none() {
            self.owned_popup_ids.clear();
        }
        self.js = None;
        let frame_owner_scope = self.resource_cache_scope;
        self.frames.reset(frame_owner_scope);
        self.raw_html.clear();
        self.cancel_pointer_drag();
        self.select_popup = None;
        self.context_reply = None;
        self.preferences_pending = false;
        self.favicon = None;
        self.font_set = fonts::FontSet::default();
        self.reset_or_preserve_net_logs_on_nav();
        self.external_stylesheets.clear();
        self.deferred_media_css.clear();
        self.static_parser_barriers.clear();
        self.parser_barriers_done = 0;
        self.pending_barrier_completion = false;
        self.stylesheets.clear();
        self.preloaded_resources.clear();
        self.in_flight_preloads.clear();
        self.preload_consumers.clear();
        self.preload_links.clear();
        self.pending_link_events.clear();
        self.reset_scan_caches();
        self.has_hover_rules = false;
        self.has_fixed_bg = false;
        self.hover_style_dirty = false;
        self.hover_changed_nodes.clear();
        self.wheel_retest_after = None;
        self.video_only_nodes.clear();
        self.deferred_tick_work = false;
        self.promoted_video_node = None;
        self.last_full_layout_at = None;
        self.last_full_js_tick_at = None;
        self.last_js_tick_at = None;
        self.last_js_tick_cost = std::time::Duration::ZERO;
        self.layout_deferrable = false;
        self.pending_passive_wheel.clear();
        self.smooth_scroll.cancel();
        self.bump_paint_epoch();
        self.styles = Rc::default();
        self.images_layout_revision = self.images_layout_revision.wrapping_add(1);
        self.images.clear();
        self.image_animations.clear();
        self.svg_sprites = Default::default();
        self.svg_cache.clear();
        self.svg_cache_fingerprints.clear();
        self.svg_cache_dark_mode = self.dark_mode;
        self.layout = None;
        self.hovered_link = None;
        self.inspected_node = None;
        self.tls_info = None;
        self.http_version = None;
        self.csp = None;
        self.cross_origin_isolated = false;
        self.js_profiling_allowed = false;
        self.document_cacheable = true;
        self.allow_fullscreen = true;
        self.permissions_policy = Default::default();
        req.referrer_policy.get_or_insert(self.http.referrer_policy);
        self.http.referrer_policy = ferrum_net::ReferrerPolicy::default();
        if self.frames.context.is_none() {
            self.http.embedder_policy = ferrum_net::EmbedderPolicy::default();
        }
        self.loaded_from_cache = false;
        self.clear_selection();
        self.interaction = InteractionState::default();
        self.pointer = pointer::Pointer::default();
        self.scroll_x = 0.0;
        self.scroll_y = 0.0;
        self.elem_scroll_x.clear();
        self.elem_scroll_y.clear();
        self.search_matches.clear();
        self.active_match = None;
        self.pending_fragment = None;
        self.url = url.clone();
        if !is_about_blank {
            self.creator_base_url = None;
            self.creator_origin = None;
        }
        self.resolve_base_url = if is_about_blank
            && !self.frames.context.as_ref().is_some_and(|c| c.opaque)
            && self.popup_sandbox.is_none_or(|sb| sb.allow_same_origin)
            && let Some(ref creator) = self.creator_base_url
            && matches!(creator.scheme.as_str(), "http" | "https")
        {
            creator.clone()
        } else {
            url.clone()
        };

        self.navigation_started = std::time::Instant::now();
        self.navigation_network = None;
        self.navigation_entry(&url, push_history, from_history);
        self.bind_history_request(&mut req,from_history);

        // 1. Internal `about:*` pages
        if url.scheme == "about" {
            if let Some(opaque) = url.opaque.as_deref()
                && let Some(query) = opaque.strip_prefix("updates?")
                && !storage.incognito
            {
                for pair in query.split('&') {
                    if let Some(("channel", val)) = pair.split_once('=')
                        && let Some(ch) = crate::updater::ReleaseChannel::parse(val)
                    {
                        let _ = crate::updater::save_channel(&storage.profile_dir, ch);
                    }
                }
            }
            if let Some(opaque) = url.opaque.as_deref()
                && (opaque == "pdf" || opaque.starts_with("pdf?"))
                && let Some((src_url, pdf, cur_page, cur_zoom)) = self.pdf_doc.as_mut()
            {
                let (req_page, req_zoom, search_q) = if opaque.contains('?') {
                    crate::pdf::parse_pdf_query_full(opaque)
                } else {
                    (*cur_page, *cur_zoom, None)
                };
                let page_idx = req_page.min(pdf.page_count().saturating_sub(1));
                *cur_page = page_idx;
                *cur_zoom = req_zoom;
                let mut fonts = FontSystem::new();
                let html = crate::pdf::build_viewer_html_with_query(
                    pdf,
                    src_url,
                    page_idx,
                    req_zoom,
                    search_q.as_deref(),
                    self.dark_mode,
                    &mut fonts,
                )
                .unwrap_or_else(|e| crate::pdf::build_error_html(src_url, &e, self.dark_mode));
                let title = pdf
                    .title
                    .clone()
                    .unwrap_or_else(|| format!("PDF ({}/{})", page_idx + 1, pdf.page_count()));
                self.install_html_document(url.clone(), html, Some(title), None, storage);
                return;
            }
            let (title,html)=self.internal_page(&url,storage);
            self.net_logs.push(NetLogEntry {
                id: ferrum_js::next_net_request_id(),
                state: NetReqState::Done,
                kind: if self.frames.context.is_some() {
                    NetInitiatorKind::Iframe
                } else {
                    NetInitiatorKind::Document
                },
                method: String::from("INTERNAL"),
                url: url.to_string(),
                status: 200,
                from_cache: false,
                content_type: String::from("text/html"),
                size_bytes: html.len(),
                encoded_body_size: 0,
                transfer_size: 0,
                started_ms: net_now_ms(),
                duration_ms: 0,
                is_subframe: self.frames.context.is_some(),
            });
            self.bump_net_ledger();
            let inherited_csp = if is_about_blank {
                self.frames
                    .context
                    .as_ref()
                    .and_then(|c| c.policy.parent_policy.clone())
            } else {
                None
            };
            self.install_html_document(url.clone(), html, Some(title), inherited_csp, storage);
            return;
        }

        // 2. `view-source:<inner_url>`
        if url.scheme == "view-source" {
            let inner_raw = url.opaque.as_deref().unwrap_or("about:home");
            let inner_url =
                Url::from_user_input(inner_raw, &storage.settings.search_template);
            if inner_url.scheme == "about" {
                let (_,raw_html)=self.internal_page(&inner_url,storage);
                let vs_html = generate_view_source_page(
                    &inner_url.to_string(),
                    &raw_html,
                    self.dark_mode,
                    self.language,
                );
                self.net_logs.push(NetLogEntry {
                    id: ferrum_js::next_net_request_id(),
                    state: NetReqState::Done,
                    kind: if self.frames.context.is_some() {
                        NetInitiatorKind::Iframe
                    } else {
                        NetInitiatorKind::Document
                    },
                    method: String::from("INTERNAL"),
                    url: url.to_string(),
                    status: 200,
                    from_cache: false,
                    content_type: String::from("text/html"),
                    size_bytes: vs_html.len(),
                    encoded_body_size: 0,
                    transfer_size: 0,
                    started_ms: net_now_ms(),
                    duration_ms: 0,
                    is_subframe: self.frames.context.is_some(),
                });
                self.bump_net_ledger();
                self.install_html_document(
                    url,
                    vs_html,
                    Some(format!("view-source:{inner_url}")),
                    None,
                    storage,
                );
            } else {
                self.title = self
                    .language
                    .strings()
                    .tab_loading_view_source_title(&inner_url.to_string());
                self.spawn_net_task(
                    HttpRequest::get(inner_url.clone()),
                    NetResourceKind::ViewSourceDocument {
                        original_url: inner_url.to_string(),
                    },
                );
            }
            return;
        }

        // 4. Async HTTP / HTTPS / File / Data fetch on worker thread
        self.pdf_doc = None;
        self.title = self
            .language
            .strings()
            .tab_loading_host_title(&url.host_header());
        self.spawn_net_task(req, NetResourceKind::MainDocument);
        self.needs_repaint = true;
    }

    fn internal_page(&self,url:&Url,storage:&mut BrowserStorage)->(String,String){
        if let Some(renderer)=&self.http.renderer{
            return renderer.peer.request(ferrum_platform::ipc::Service::Internal,
                &(renderer.document,url.clone(),self.dark_mode)).unwrap_or_default();
        }
        storage.refresh_internal_pages();
        generate_internal_page(&url.to_string(),url.opaque.as_deref().unwrap_or("home"),storage,&self.http,self.dark_mode)
    }

    fn link_media_matches(&self, el: &ferrum_html::ElementData) -> bool {
        let viewport = MediaViewport {
            width: (self.viewport_w / self.zoom).max(120.0),
            height: (self.viewport_h / self.zoom).max(120.0),
            dark_mode: self.dark_mode,
            reduced_motion: self.js.as_ref().map_or(self.reduced_motion, |js| js.reduced_motion),
        };
        el.get_attr("media").is_none_or(|v| {
            v.trim().is_empty() || ferrum_css::parser::matches_media_query(v, viewport)
        })
    }

    fn build_preload_request(
        rt: &JsRuntime,
        nid: NodeId,
        url: Url,
        as_kind: PreloadAs,
        parser_inserted: bool,
    ) -> HttpRequest {
        let mut req = rt.element_request(nid, url, as_kind.resource_kind(), parser_inserted);
        if as_kind.requires_cors()
            && let Some(policy) = &mut req.resource
            && policy.cors.is_none()
        {
            policy.cors = Some(ferrum_net::Credentials::SameOrigin);
            req.no_cors = false;
        }
        req
    }

    fn enqueue_cached_net_msg(
        &mut self,
        req_method: String,
        req_url: String,
        kind: NetResourceKind,
        result: Result<HttpResponse, String>,
        decoded: Option<ImageResource>,
        font: Option<Arc<ferrum_render::TrueTypeFont>>,
        stylesheet: Option<Stylesheet>,
        parsed_script: Option<Result<ferrum_js::PreParsedScript, String>>,
        no_store: bool,
    ) {
        if matches!(kind, NetResourceKind::Preload { .. }) {
            self.pending_preload_requests += 1;
        } else {
            self.pending_requests += 1;
            if matches!(kind, NetResourceKind::Stylesheet { .. }) {
                self.pending_css_requests += 1;
            }
        }
        let req_id = ferrum_js::next_net_request_id();
        let started_at = std::time::Instant::now();
        self.register_net_log_entry(
            req_id,
            NetReqState::Pending,
            self.net_initiator_kind(&kind),
            &req_method,
            &req_url,
            started_at,
        );
        let _ = self.tx.send(NetWorkerMsg {
            req_id,
            started_at,
            generation: self.fetch_generation,
            kind,
            req_method,
            req_url,
            result,
            decoded,
            favicon: None,
            font,
            stylesheet,
            parsed_script,
            from_preload: true,
            no_store,
        });
        if let Some(waker) = &self.net_waker {
            waker();
        }
    }

    fn start_preload(&mut self, nid: NodeId, url: Url, as_kind: PreloadAs, req: HttpRequest) {
        let key = PreloadKey::from_request(
            url.to_string(),
            as_kind,
            &req,
            false,
            self.csp.is_some(),
        );
        self.preload_links.insert(nid, key.clone());
        if let Some(policy) = &req.resource
            && policy.check(&req).is_err()
        {
            self.pending_link_events
                .push_back((nid, "error", Some(key)));
            return;
        }
        if let Some(entry) = self.preloaded_resources.get(&key) {
            let ok = entry.ok
                && (req.integrity.is_empty()
                    || entry
                        .response
                        .as_ref()
                        .is_some_and(|r| ferrum_net::verify_integrity(&req.integrity, &r.body)));
            self.pending_link_events
                .push_back((nid, if ok { "load" } else { "error" }, Some(key)));
            return;
        }
        if let Some(waiters) = self.in_flight_preloads.get_mut(&key) {
            if let Some(existing) = waiters.iter_mut().find(|(id, _)| *id == nid) {
                existing.1 = req;
            } else {
                waiters.push((nid, req));
            }
            return;
        }
        if self.preloaded_resources.len() + self.in_flight_preloads.len() >= 160 {
            return;
        }
        let integrity = req.integrity.clone();
        self.in_flight_preloads
            .insert(key.clone(), vec![(nid, req.clone())]);
        self.spawn_net_task(req, NetResourceKind::Preload { key, integrity });
    }

    fn try_fulfill_from_preload(
        &mut self,
        req: HttpRequest,
        kind: NetResourceKind,
    ) -> Result<(), (HttpRequest, NetResourceKind)> {
        if req.same_origin_only
            || (req.no_cors && req.resource.as_ref().and_then(|p| p.cors).is_some())
        {
            return Err((req, kind));
        }
        let (as_kind, is_webfont) = match &kind {
            NetResourceKind::Stylesheet { .. } => (PreloadAs::Style, false),
            NetResourceKind::ExternalScript { .. } => (PreloadAs::Script, false),
            NetResourceKind::Image { .. } => (PreloadAs::Image, false),
            NetResourceKind::WebFont => (PreloadAs::Font, true),
            _ => return Err((req, kind)),
        };
        let key = PreloadKey::from_request(
            req.url.to_string(),
            as_kind,
            &req,
            is_webfont,
            self.csp.is_some(),
        );
        if let Some(entry) = self.preloaded_resources.get(&key)
            && entry.ok
            && let Some(resp) = &entry.response
        {
            let check_url = |target: &Url| -> bool {
                match as_kind {
                    PreloadAs::Font => self
                        .csp
                        .as_ref()
                        .is_none_or(|p| p.allows_url("font-src", &self.url, target)),
                    _ => req.resource.as_ref().is_none_or(|p| {
                        if *target == req.url {
                            p.check(&req).is_ok()
                        } else {
                            let mut hop_req = req.clone();
                            hop_req.url = target.clone();
                            p.check(&hop_req).is_ok()
                        }
                    }),
                }
            };
            let policy_ok = check_url(&req.url)
                && (resp.final_url == req.url || check_url(&resp.final_url));
            let integrity_ok = req.integrity.is_empty()
                || ferrum_net::verify_integrity(&req.integrity, &resp.body);
            // The consumer additionally inherits `no-store` from the preload
            // itself: re-parsing its bytes must not make them cacheable.
            let no_store = entry.no_store || request_blocks_processed_cache(&req);
            // HTML "consume a preloaded resource": remove the entry once claimed
            // so later loads follow normal HTTP caching (e.g. `Cache-Control: no-store`).
            let mut entry = self.preloaded_resources.remove(&key).unwrap();
            if !policy_ok || !integrity_ok {
                self.enqueue_cached_net_msg(
                    req.method,
                    req.url.to_string(),
                    kind,
                    Err("SecurityError: preloaded resource failed policy or integrity check".into()),
                    None,
                    None,
                    None,
                    None,
                    no_store,
                );
                return Ok(());
            }
            let mut cached_resp = entry.response.take().unwrap();
            cached_resp.from_cache = true;
            let stylesheet = if as_kind == PreloadAs::Style {
                entry.stylesheet.take()
            } else {
                None
            };
            let decoded = if as_kind == PreloadAs::Image {
                entry.decoded_image.take()
            } else {
                None
            };
            let font = if as_kind == PreloadAs::Font {
                entry.decoded_font.take()
            } else {
                None
            };
            let parsed_script = if as_kind == PreloadAs::Script {
                entry.parsed_script.take()
            } else {
                None
            };
            self.enqueue_cached_net_msg(
                req.method,
                req.url.to_string(),
                kind,
                Ok(cached_resp),
                decoded,
                font,
                stylesheet,
                parsed_script,
                no_store,
            );
            return Ok(());
        }
        if self.in_flight_preloads.contains_key(&key) {
            self.preload_consumers
                .entry(key)
                .or_default()
                .push((req, kind));
            self.pending_requests += 1;
            return Ok(());
        }
        Err((req, kind))
    }

    fn drain_pending_link_events(&mut self) {
        if self.pending_link_events.is_empty() {
            return;
        }
        let events = std::mem::take(&mut self.pending_link_events);
        if !self.js_enabled {
            return;
        }
        if let Some(js) = &mut self.js {
            for (nid, event_type, expected_key) in events {
                if ferrum_js::Interrupt::requested() {
                    break;
                }
                if let Some(ref key) = expected_key
                    && self.preload_links.get(&nid) != Some(key)
                {
                    continue;
                }
                let _ = dispatch_dom_event(
                    js,
                    Some(nid),
                    DomEventInit {
                        event_type: String::from(event_type),
                        bubbles: false,
                        cancelable: false,
                        ..Default::default()
                    },
                );
                if js.dom_mutated {
                    self.needs_style_and_layout = true;
                    self.needs_repaint = true;
                }
            }
        }
    }

    fn scan_dynamic_links(&mut self) {
        let Some(js) = &self.js else {
            return;
        };
        // `<link>` discovery depends on tree/attribute mutations, which bump
        // `layout_generation`, plus the media inputs carried by the scan key;
        // class/style-only updates (hover toggles, paint-only animations) do
        // not force a whole-DOM rescan.
        let key = self.scan_key(js);
        if self.last_link_scan == Some(key) {
            return;
        }
        self.last_link_scan = Some(key);

        let mut pending_css: Vec<(usize, Url, NodeId, String, HttpRequest)> = Vec::new();
        let mut pending_preloads: Vec<(NodeId, Url, PreloadAs, HttpRequest)> = Vec::new();
        let mut blocked_links: Vec<NodeId> = Vec::new();
        let mut active_preload_nodes: HashSet<NodeId> = HashSet::new();

        for (nid, _) in js.doc.active_elements(self.js_enabled) {
            let Some(el) = js.doc.as_element(nid) else {
                continue;
            };
            if el.tag_name != "link" {
                continue;
            }
            let Some(rel) = el.get_attr("rel") else {
                continue;
            };
            let href = el.get_attr("href").map(str::trim).filter(|s| !s.is_empty());
            if rel_has_token(rel, "stylesheet")
                && let Some(href_str) = href
                && let Ok(u) = self.resolve_base_url.join(href_str)
            {
                let key = u.to_string();
                if self.fetched_css_urls.len() < 160 && self.fetched_css_urls.insert((nid, key)) {
                    let allowed = self
                        .csp
                        .as_ref()
                        .map(|p| p.allows_stylesheet(&self.url, &u, el.get_attr("nonce")))
                        .unwrap_or(true);
                    if allowed {
                        self.next_dynamic_style_order += 1;
                        let req = js.element_request(nid, u.clone(), ferrum_net::ResourceKind::Style, false);
                        pending_css.push((
                            self.next_dynamic_style_order,
                            u,
                            nid,
                            href_str.to_owned(),
                            req,
                        ));
                    } else {
                        blocked_links.push(nid);
                    }
                }
            }
            if rel_has_token(rel, "preload") {
                active_preload_nodes.insert(nid);
                if let Some(href_str) = href
                    && let Some(as_kind) = el.get_attr("as").and_then(PreloadAs::parse)
                    && self.link_media_matches(el)
                    && let Ok(u) = self.resolve_base_url.join(href_str)
                {
                    let req = Self::build_preload_request(js, nid, u.clone(), as_kind, false);
                    let key = PreloadKey::from_request(
                        u.to_string(),
                        as_kind,
                        &req,
                        false,
                        self.csp.is_some(),
                    );
                    let already = self.preload_links.get(&nid) == Some(&key);
                    if !already {
                        pending_preloads.push((nid, u, as_kind, req));
                    }
                }
            }
        }
        self.preload_links
            .retain(|nid, _| active_preload_nodes.contains(nid));
        for nid in blocked_links {
            self.pending_link_events.push_back((nid, "error", None));
        }
        for (nid, url, as_kind, req) in pending_preloads {
            self.start_preload(nid, url, as_kind, req);
        }
        for (order_idx, _css_url, link_nid, href, req) in pending_css {
            self.spawn_net_task(
                req,
                NetResourceKind::Stylesheet {
                    order_idx,
                    link_nid: Some(link_nid),
                    owner: (link_nid, href),
                },
            );
        }
    }

    fn spawn_net_task(&mut self, mut req: HttpRequest, kind: NetResourceKind) {
        use ferrum_net::{ResourceKind,ResourcePolicy};
        match &kind {
            NetResourceKind::Stylesheet { link_nid, .. } if req.resource.is_none() => {
                if let Some(id)=*link_nid && let Some(js)=&self.js {
                    req=js.element_request(id,req.url,ResourceKind::Style,true);
                } else {
                    req.resource=Some(ResourcePolicy::new(ResourceKind::Style,self.csp.clone()));
                    req.no_cors = true;
                }
            }
            NetResourceKind::Image{..}|NetResourceKind::Favicon if req.resource.is_none()=>{
                req.resource=Some(ResourcePolicy::new(ResourceKind::Image,self.csp.clone()));
                req.no_cors = true;
            }
            _=>{}
        }
        let (req, kind) = match self.try_fulfill_from_preload(req, kind) {
            Ok(()) => return,
            Err(pair) => pair,
        };
        if matches!(kind, NetResourceKind::Preload { .. }) {
            self.pending_preload_requests += 1;
        } else {
            self.pending_requests += 1;
            if matches!(kind, NetResourceKind::Stylesheet { .. }) {
                self.pending_css_requests += 1;
            }
        }
        let req_id = ferrum_js::next_net_request_id();
        let started_at = std::time::Instant::now();
        self.register_net_log_entry(
            req_id,
            NetReqState::Queued,
            self.net_initiator_kind(&kind),
            &req.method,
            &req.url.to_string(),
            started_at,
        );
        self.queue.enqueue((req_id, started_at, req, kind));
        self.pump_network();
    }

    fn css_response_allowed(resp: &HttpResponse) -> bool {
        if resp.status >= 400 {
            return false;
        }
        let ct = resp.content_type().unwrap_or("").to_ascii_lowercase();
        let blocked_mime = !ct.is_empty()
            && !ct.contains("css")
            && (ct.contains("html")
                || ct.contains("javascript")
                || ct.contains("json")
                || ct.contains("text/plain")
                || ct.contains("xml")
                || ct.contains("image/")
                || resp.nosniff);
        !blocked_mime
    }

    fn script_response_allowed(resp: &HttpResponse) -> bool {
        let mime = resp
            .content_type()
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let script_mime = ferrum_js::vm::javascript_mime(&mime);
        let blocked = resp.nosniff && !script_mime
            || mime.starts_with("image/")
            || mime.starts_with("audio/")
            || mime.starts_with("video/")
            || matches!(
                mime.as_str(),
                "text/csv" | "text/html" | "application/xhtml+xml" | "application/pdf"
            );
        (200..300).contains(&resp.status) && !blocked
    }

    fn pump_network(&mut self) {
        while self.active_downloads < startup::MAX_DOWNLOADS {
            let Some((req_id, started_at, req, kind)) = self.queue.next() else { break; };
            self.mark_net_log_pending(req_id);
            self.active_downloads += 1;
            let generation = self.fetch_generation;
            let tx = self.tx.clone();
            let net_waker = self.net_waker.clone();
            let client = self.http.clone();
            let req_method = req.method.clone();
            let req_url = req.url.to_string();
            let alive = Arc::downgrade(&self.loading);
            let current = alive.clone();
            let js_enabled = self.js_enabled;
            let js_profiling_allowed = self.js_profiling_allowed;
            let resource_cache_scope = self.resource_cache_scope;
            let resource_cache_generation =
                crate::resource_cache::scope_generation(resource_cache_scope);
            let request_no_store = request_blocks_processed_cache(&req);
            let ast_budget = tab_ast_budget();
            let font_origin = matches!(kind,NetResourceKind::WebFont)
                .then(||(self.url.clone(),self.csp.clone()));
            ferrum_net::dispatch_http(
                move || {
                    if alive.upgrade().is_none() {
                        return Err("Navigation cancelled".into());
                    }
                    let client = client.with_request_lifetime(alive);
                    if let Some((origin,csp))=font_origin {
                        client.fetch_font(req.url, &origin, csp.as_ref())
                    } else {
                        client.send(req)
                    }
                },
                move |result| {
                    if current.upgrade().is_none() { return; }
                    let needs_pool = result.is_ok()
                        && matches!(
                            kind,
                            NetResourceKind::Image { .. }
                                | NetResourceKind::Favicon
                                | NetResourceKind::WebFont
                                | NetResourceKind::Stylesheet { .. }
                                | NetResourceKind::ExternalScript { .. }
                                | NetResourceKind::Preload {
                                    key: PreloadKey {
                                        as_kind: PreloadAs::Style
                                            | PreloadAs::Script
                                            | PreloadAs::Image
                                            | PreloadAs::Font,
                                        ..
                                    },
                                    ..
                                }
                        );
                    if !needs_pool {
                        let _ = tx.send(NetWorkerMsg {
                            req_id,
                            started_at,
                            generation,
                            kind,
                            req_method,
                            req_url,
                            result,
                            decoded: None,
                            favicon: None,
                            font: None,
                            stylesheet: None,
                            parsed_script: None,
                            from_preload: false,
                            no_store: request_no_store,
                        });
                        if let Some(waker) = &net_waker {
                            waker();
                        }
                        return;
                    }
                    // Free the HTTP transport worker immediately and run CPU-bound
                    // image decoding, CSS parsing, WebFont decoding, and JS script
                    // pre-parsing in parallel across cores on `TabPool`!
                    kind.worker_pool().spawn(move || {
                        if current.upgrade().is_none() {
                            return;
                        }
                        let mut decoded = None;
                        let mut favicon = None;
                        let mut font = None;
                        let mut stylesheet = None;
                        let mut parsed_script = None;
                        if let Ok(resp) = &result {
                            let cacheable = !request_no_store
                                && crate::resource_cache::response_cacheable(resp);
                            match &kind {
                                NetResourceKind::Image { .. } if resp.status < 400 => {
                                    decoded = std::panic::catch_unwind(|| {
                                        crate::resource_cache::decode_image_response(
                                            resp,
                                            resource_cache_scope,
                                            resource_cache_generation,
                                            cacheable,
                                            resp.origin_tainted,
                                        )
                                    })
                                    .ok()
                                    .flatten();
                                }
                                NetResourceKind::Favicon if resp.status < 400 => {
                                    favicon = std::panic::catch_unwind(|| decode_image(&resp.body))
                                        .ok()
                                        .and_then(Result::ok);
                                }
                                NetResourceKind::WebFont => {
                                    font = std::panic::catch_unwind(|| {
                                        fonts::decode_cached(
                                            resp,
                                            resource_cache_scope,
                                            resource_cache_generation,
                                            cacheable,
                                        )
                                    })
                                    .ok()
                                    .flatten();
                                }
                                NetResourceKind::Stylesheet { .. }
                                    if Self::css_response_allowed(resp) =>
                                {
                                    stylesheet = std::panic::catch_unwind(|| {
                                        parse_stylesheet_for_response(
                                            resp,
                                            resource_cache_scope,
                                            resource_cache_generation,
                                            cacheable,
                                        )
                                    })
                                    .ok();
                                }
                                NetResourceKind::ExternalScript { .. }
                                    if js_enabled && Self::script_response_allowed(resp) =>
                                {
                                    parsed_script = std::panic::catch_unwind(|| {
                                        crate::resource_cache::parse_script_response(
                                            resp,
                                            resource_cache_scope,
                                            resource_cache_generation,
                                            cacheable && !js_profiling_allowed,
                                            ast_budget,
                                        )
                                    })
                                    .ok();
                                }
                                NetResourceKind::Preload {
                                    key: PreloadKey { as_kind, .. },
                                    ..
                                } if (200..300).contains(&resp.status) => {
                                    match as_kind {
                                        PreloadAs::Style if Self::css_response_allowed(resp) => {
                                            stylesheet = std::panic::catch_unwind(|| {
                                                parse_stylesheet_for_response(
                                                    resp,
                                                    resource_cache_scope,
                                                    resource_cache_generation,
                                                    cacheable,
                                                )
                                            })
                                            .ok();
                                        }
                                        PreloadAs::Script
                                            if js_enabled && Self::script_response_allowed(resp) =>
                                        {
                                            parsed_script = std::panic::catch_unwind(|| {
                                                crate::resource_cache::parse_script_response(
                                                    resp,
                                                    resource_cache_scope,
                                                    resource_cache_generation,
                                                    cacheable && !js_profiling_allowed,
                                                    ast_budget,
                                                )
                                            })
                                            .ok();
                                        }
                                        PreloadAs::Image => {
                                            decoded = std::panic::catch_unwind(|| {
                                                crate::resource_cache::decode_image_response(
                                                    resp,
                                                    resource_cache_scope,
                                                    resource_cache_generation,
                                                    cacheable,
                                                    resp.origin_tainted,
                                                )
                                            })
                                            .ok()
                                            .flatten();
                                        }
                                        PreloadAs::Font => {
                                            font = std::panic::catch_unwind(|| {
                                                fonts::decode_cached(
                                                    resp,
                                                    resource_cache_scope,
                                                    resource_cache_generation,
                                                    cacheable,
                                                )
                                            })
                                            .ok()
                                            .flatten();
                                        }
                                        _ => {}
                                    }
                                }
                                _ => {}
                            }
                        }
                        if current.upgrade().is_some() {
                            let _ = tx.send(NetWorkerMsg {
                                req_id,
                                started_at,
                                generation,
                                kind,
                                req_method,
                                req_url,
                                result,
                                decoded,
                                favicon,
                                font,
                                stylesheet,
                                parsed_script,
                                from_preload: false,
                                no_store: request_no_store,
                            });
                            if let Some(waker) = &net_waker {
                                waker();
                            }
                        }
                    });
                },
            );
        }
    }

    fn install_html_document(
        &mut self,
        final_url: Url,
        html: String,
        fallback_title: Option<String>,
        csp: Option<CspPolicy>,
        storage: &mut BrowserStorage,
    ) {
        let mut doc = parse_html(&html);
        let url_str = final_url.to_string();
        doc.set_doc_meta(
            doc.root(),
            "text/html",
            &url_str,
            true,
            ferrum_html::DocWrapperKind::HtmlDocument,
        );
        self.install_document(final_url, html, doc, fallback_title, csp, storage);
    }

    /// Installs an `about:srcdoc` document; its compatibility mode is fixed to
    /// no-quirks regardless of doctype or `document.open()/write()/close()`.
    fn install_srcdoc_document(
        &mut self,
        final_url: Url,
        html: String,
        fallback_title: Option<String>,
        csp: Option<CspPolicy>,
        storage: &mut BrowserStorage,
    ) {
        let mut doc = parse_html(&html);
        let url_str = final_url.to_string();
        doc.set_doc_meta(
            doc.root(),
            "text/html",
            &url_str,
            true,
            ferrum_html::DocWrapperKind::HtmlDocument,
        );
        doc.set_fixed_no_quirks(doc.root(), true);
        self.install_document(final_url, html, doc, fallback_title, csp, storage);
    }

    fn install_document(
        &mut self,
        final_url: Url,
        html: String,
        doc: Document,
        fallback_title: Option<String>,
        csp: Option<CspPolicy>,
        storage: &mut BrowserStorage,
    ) {
        self.font_set = fonts::FontSet::default();
        self.redirect_entry(&final_url);
        self.document_method = self.navigation_method.clone();
        self.document_no_store = self.navigation_no_store;
        let document_method = self.document_method.clone();
        if let Some(entry) = self.entries.get_mut(self.history_idx) {
            entry.method = document_method;
        }
        self.pagehide_emitted_gen = None;
        self.restored_from_bfcache = false;
        self.url = final_url.clone();
        let mut csp=csp;
        if let Some(head)=doc.head() {
            for id in doc.element_children(head) {
                if let Some(el)=doc.as_element(id) && el.tag_name=="meta"
                    && el.get_attr("http-equiv").is_some_and(|v|v.eq_ignore_ascii_case("content-security-policy"))
                    && let Some(content)=el.get_attr("content"){
                    csp.get_or_insert_with(CspPolicy::default).add_meta(content);
                }
            }
        }
        self.csp = csp.clone();
        self.raw_html = html.clone();
        self.external_stylesheets.clear();
        self.deferred_media_css.clear();
        self.static_parser_barriers.clear();
        self.parser_barriers_done = 0;
        self.pending_barrier_completion = false;
        self.stylesheets.clear();
        self.preloaded_resources.clear();
        self.in_flight_preloads.clear();
        self.preload_consumers.clear();
        self.preload_links.clear();
        self.pending_link_events.clear();
        self.reset_scan_caches();
        self.has_hover_rules = false;
        self.has_fixed_bg = false;
        self.hover_style_dirty = false;
        self.hover_changed_nodes.clear();
        self.wheel_retest_after = None;
        self.video_only_nodes.clear();
        self.deferred_tick_work = false;
        self.promoted_video_node = None;
        self.last_full_layout_at = None;
        self.last_full_js_tick_at = None;
        self.last_js_tick_at = None;
        self.last_js_tick_cost = std::time::Duration::ZERO;
        self.layout_deferrable = false;
        self.pending_passive_wheel.clear();
        self.smooth_scroll.cancel();
        self.bump_paint_epoch();
        self.fetched_bg_urls.clear();
        self.fetched_css_urls.clear();
        self.fetched_img_urls.clear();
        self.svg_sprites = Default::default();
        self.image_queue = Default::default();
        // Only a visible top-level renderer guarantees a presentation loop.
        // Offscreen documents and child realms may never paint on their own.
        self.queue.begin(self.page_visible);
        self.image_animations.retain_present(&self.images);
        self.suppress_char = false;
        self.edited_field = None;
        self.window_load_fired = false;
        self.document_interactive = false;
        self.ordered_scripts.clear();
        self.blocking_styles.clear();
        self.defer_scripts.clear();
        self.dynamic_ordered_scripts.clear();
        self.scripts_ready.clear();
        self.next_script_seq = 1;
        self.dom_load_events_fired = false;
        self.complete_state_announced = false;
        self.pending_async_scripts.clear();
        self.interaction.focused = None;
        self.next_dynamic_style_order = 10_000;
        self.svg_cache.clear();

        for id in doc.get_elements_by_tag_name(doc.root(), "meta") {
            if let Some(meta) = doc.as_element(id)
                && meta.get_attr("name").is_some_and(|n| n.eq_ignore_ascii_case("referrer"))
                && let Some(policy) = meta.get_attr("content").and_then(ferrum_net::ReferrerPolicy::parse)
            {
                self.http.referrer_policy = policy;
            }
        }
        let fallback_base = if final_url.scheme == "about"
            && final_url.opaque.as_deref() == Some("blank")
            && !self.frames.context.as_ref().is_some_and(|c| c.opaque)
            && self.popup_sandbox.is_none_or(|sb| sb.allow_same_origin)
            && let Some(ref creator) = self.creator_base_url
            && matches!(creator.scheme.as_str(), "http" | "https")
        {
            creator.clone()
        } else {
            final_url.clone()
        };
        let resolve_base = doc
            .base_href()
            .and_then(|bh| fallback_base.join(&bh).ok())
            .filter(|url| fallback_base.allows_navigation_to(url)
                && csp.as_ref().is_none_or(|p| p.allows_url("base-uri", &final_url, url)))
            .unwrap_or(fallback_base);
        self.resolve_base_url = resolve_base.clone();

        let mut inline_sheets = HashMap::new();
        let mut inline_style_raw: Vec<(usize, NodeId, Option<NodeId>, String, Option<String>)> =
            Vec::new();
        let mut style_order = 0usize;
        let mut external_css = Vec::new();
        let mut deferred_media_css: Vec<DeferredMediaCss> = Vec::new();
        let mut static_parser_barriers: HashSet<NodeId> = HashSet::new();
        let mut preloads: Vec<(NodeId, Url, PreloadAs)> = Vec::new();
        let mut scripts = Vec::new();
        let mut unstarted_scripts: Vec<NodeId> = Vec::new();
        let mut blocked_script_warnings: Vec<String> = Vec::new();
        let mut image_urls: Vec<(String, Url)> = Vec::new();
        let mut sprite_requests = Vec::new();
        let mut favicon_url: Option<Url> = None;

        for (nid,scope) in doc.active_elements(self.js_enabled) {
            let Some(el) = doc.as_element(nid) else {
                continue;
            };
            match el.tag_name.as_str() {
                "style" => {
                    let css_text = doc.text_content(nid);
                    if !css_text.trim().is_empty() && csp.as_ref().is_none_or(|p|
                        p.allows_style_source(el.get_attr("nonce"), &css_text)) {
                        style_order += 1024;
                        inline_style_raw.push((
                            style_order,
                            nid,
                            scope,
                            css_text,
                            el.get_attr("nonce").map(str::to_owned),
                        ));
                    }
                }
                "link" => {
                    let rel = el.get_attr("rel").unwrap_or("");
                    if let Some(href) = el.get_attr("href").map(str::trim).filter(|s| !s.is_empty()) {
                        let is_stylesheet = rel_has_token(rel, "stylesheet");
                        let is_preload = rel_has_token(rel, "preload");
                        if is_stylesheet {
                            if let Ok(u) = resolve_base.join(href) {
                                let allowed = csp
                                    .as_ref()
                                    .map(|p| p.allows_stylesheet(&final_url, &u, el.get_attr("nonce")))
                                    .unwrap_or(true);
                                if allowed {
                                    style_order += 1024;
                                    self.fetched_css_urls.insert((nid, u.to_string()));
                                    let entry = (style_order, u, Some(nid), (nid, href.to_owned()));
                                    if self.link_media_matches(el) {
                                        external_css.push(entry);
                                    } else {
                                        let (order_idx, url, link_nid, owner) = entry;
                                        deferred_media_css.push(DeferredMediaCss {
                                            order_idx,
                                            url,
                                            link_nid,
                                            owner,
                                            after_barriers: scripts.len(),
                                        });
                                    }
                                } else {
                                    self.pending_link_events.push_back((nid, "error", None));
                                }
                            }
                        }
                        if is_preload
                            && let Some(as_kind) = el.get_attr("as").and_then(PreloadAs::parse)
                            && self.link_media_matches(el)
                            && let Ok(u) = resolve_base.join(href)
                        {
                            preloads.push((nid, u, as_kind));
                        }
                        if !is_stylesheet
                            && !is_preload
                            && rel.to_ascii_lowercase().contains("icon")
                            && favicon_url.is_none()
                        {
                            favicon_url = resolve_base.join(href).ok();
                        }
                    }
                }
                "template" => {
                    unstarted_scripts.extend(ferrum_js::web_apis::parsed_template_scripts(&doc, nid));
                }
                "script" if matches!(
                    el.namespace_uri.as_deref(),
                    Some("http://www.w3.org/1999/xhtml" | "http://www.w3.org/2000/svg")
                ) => {
                    if el.raw_text_unterminated {
                        // EOF in the text insertion mode marks the script as
                        // already started: reinsertion must not execute it.
                        continue;
                    }
                    let src_opt = ferrum_js::script_source_attr(el);
                    if src_opt.is_none() && doc.child_text_content(nid).is_empty() {
                        // HTML §4.12.1.1 Step 5: empty inline `<script></script>` returns
                        // before setting `already started`.
                        unstarted_scripts.push(nid);
                        continue;
                    }
                    let block_kind = ferrum_js::classify_script_element(el);
                    if block_kind == ferrum_js::ScriptBlockKind::DataBlock {
                        unstarted_scripts.push(nid);
                        continue;
                    }
                    if block_kind == ferrum_js::ScriptBlockKind::Classic
                        && el.namespace_uri.as_deref() == Some("http://www.w3.org/1999/xhtml")
                        && el.get_attr("nomodule").is_some()
                    {
                        continue;
                    }
                    let nonce = el.get_attr("nonce");
                    let is_async = el.get_attr("async").is_some();
                    let is_defer = el.get_attr("defer").is_some()
                        || block_kind == ferrum_js::ScriptBlockKind::Module;
                    if let Some(raw_src) = src_opt {
                        if block_kind == ferrum_js::ScriptBlockKind::ImportMap {
                            continue;
                        }
                        let trimmed_src = raw_src.trim_matches(|c: char| {
                            matches!(c, '\t' | '\n' | '\x0C' | '\r' | ' ')
                        });
                        if !trimmed_src.is_empty()
                            && let Ok(u) = resolve_base.join(trimmed_src)
                        {
                            let allowed = csp
                                .as_ref()
                                .map(|p| {
                                    p.allows_script(
                                        &final_url,
                                        &u,
                                        nonce,
                                        el.get_attr("integrity").unwrap_or_default(),
                                        true,
                                    )
                                })
                                .unwrap_or(true);
                            if allowed {
                                scripts.push((
                                    nid,
                                    block_kind,
                                    Some(Ok(u)),
                                    String::new(),
                                    is_async,
                                    is_defer,
                                    style_order,
                                ));
                            } else {
                                blocked_script_warnings.push(format!(
                                    "Blocked script by Content-Security-Policy: {u}"
                                ));
                            }
                        } else {
                            scripts.push((
                                nid,
                                block_kind,
                                Some(Err(())),
                                String::new(),
                                is_async,
                                is_defer,
                                style_order,
                            ));
                        }
                    } else {
                        let code = doc.child_text_content(nid);
                        let allowed = csp
                            .as_ref()
                            .map(|p| p.allows_script_source(nonce, &code))
                            .unwrap_or(true);
                        if allowed {
                            scripts.push((
                                nid,
                                block_kind,
                                None,
                                code,
                                is_async && block_kind == ferrum_js::ScriptBlockKind::Module,
                                false,
                                style_order,
                            ));
                        } else {
                            blocked_script_warnings.push(String::from(
                                "Blocked inline script by Content-Security-Policy",
                            ));
                        }
                    }
                }
                "img" => {}
                "input" | "textarea" => {
                    if el.tag_name == "input"
                        && el
                            .get_attr("type")
                            .is_some_and(|t| t.eq_ignore_ascii_case("image"))
                        && let Some(src) = el.get_attr("src").filter(|s| !s.trim().is_empty())
                        && !self.images.contains_key(src)
                        && self.fetched_img_urls.len() < 1024
                        && self.fetched_img_urls.insert(src.to_owned())
                        && let Ok(u) = resolve_base.join_subresource(src)
                    {
                        let allowed = !u.scheme.eq_ignore_ascii_case("javascript")
                            && csp
                                .as_ref()
                                .is_none_or(|p| p.allows_url("img-src", &final_url, &u));
                        if allowed {
                            if u.scheme == "data" {
                                if let Ok(resp) = self.http.send(HttpRequest::get(u))
                                    && let Ok(mut img) = decode_image_resource(&resp.body)
                                {
                                    self.register_image_resource(&mut img);
                                    self.images_layout_revision = self.images_layout_revision.wrapping_add(1);
                                    self.images.insert(src.to_owned(), img);
                                }
                            } else if matches!(u.scheme.as_str(), "http" | "https")
                                || (u.scheme == "file" && final_url.allows_navigation_to(&u))
                            {
                                image_urls.push((src.to_owned(), u));
                            }
                        }
                    }
                }
                "use" if el.namespace == ferrum_html::Namespace::Svg => {
                    if self.frames.context.as_ref().is_none_or(|ctx| !ctx.opaque)
                        && self.popup_sandbox.is_none_or(|sb| sb.allow_same_origin)
                        && let Some(req) = images::sprite_request(
                            Rc::make_mut(&mut self.svg_sprites), el, &resolve_base, &final_url, csp.as_ref(),
                        )
                    {
                        sprite_requests.push(req);
                    }
                }
                "image" if el.namespace == ferrum_html::Namespace::Svg => {
                    if let Some(href) = el
                        .get_attr("href")
                        .or_else(|| el.get_attr("xlink:href"))
                        .filter(|s| !s.trim().is_empty())
                        && !self.images.contains_key(href)
                        && self.fetched_img_urls.len() < 1024
                        && self.fetched_img_urls.insert(href.to_owned())
                        && let Ok(u) = resolve_base.join_subresource(href)
                    {
                        let allowed = !u.scheme.eq_ignore_ascii_case("javascript")
                            && csp
                                .as_ref()
                                .is_none_or(|p| p.allows_url("img-src", &final_url, &u));
                        if allowed {
                            if u.scheme == "data" {
                                if let Ok(resp) = self.http.send(HttpRequest::get(u))
                                    && let Ok(mut img) = decode_image_resource(&resp.body)
                                {
                                    self.register_image_resource(&mut img);
                                    self.images_layout_revision = self.images_layout_revision.wrapping_add(1);
                                    self.images.insert(href.to_owned(), img);
                                }
                            } else if matches!(u.scheme.as_str(), "http" | "https")
                                || (u.scheme == "file" && final_url.allows_navigation_to(&u))
                            {
                                image_urls.push((href.to_owned(), u));
                            }
                        }
                    }
                }
                "object" => {
                    if let Some(data) = el.get_attr("data").filter(|s| !s.trim().is_empty()) {
                        self.fetched_img_urls.insert(data.to_owned());
                        if let Ok(u) = resolve_base.join(data) {
                            if u.scheme == "data" {
                                if let Ok(resp) = self.http.send(HttpRequest::get(u))
                                    && resp
                                        .content_type()
                                        .unwrap_or("")
                                        .to_ascii_lowercase()
                                        .starts_with("image/")
                                    && let Ok(mut img) = decode_image_resource(&resp.body)
                                {
                                    self.register_image_resource(&mut img);
                                    self.images_layout_revision = self.images_layout_revision.wrapping_add(1);
                                    self.images.insert(data.to_owned(), img);
                                }
                            } else if matches!(u.scheme.as_str(), "http" | "https") {
                                image_urls.push((data.to_owned(), u));
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        // Parse multiple inline `<style>` sheets in parallel across CPU cores when non-trivial.
        let total_inline_css: usize = inline_style_raw.iter().map(|(_, _, _, s, _)| s.len()).sum();
        let parsed_inline = if inline_style_raw.len() >= 2 && total_inline_css >= 8192 {
            pool::TabPool::parser().parallel_map(
                inline_style_raw,
                |(ord, nid, scope, css_text, nonce)| {
                    let mut sheet = parse_stylesheet(&css_text);
                    sheet.scope = scope;
                    (ord, nid, css_text, nonce, sheet)
                },
            )
        } else {
            inline_style_raw
                .into_iter()
                .map(|(ord, nid, scope, css_text, nonce)| {
                    let mut sheet = parse_stylesheet(&css_text);
                    sheet.scope = scope;
                    (ord, nid, css_text, nonce, sheet)
                })
                .collect()
        };
        for (base_ord, nid, css_text, nonce, sheet) in parsed_inline {
            for (imp_idx, imp) in sheet.imports.iter().enumerate() {
                if let Ok(u) = resolve_base.join(imp) {
                    let allowed = csp
                        .as_ref()
                        .map(|p| p.allows_stylesheet(&final_url, &u, nonce.as_deref()))
                        .unwrap_or(true);
                    if allowed {
                        let imp_ord = base_ord + 1 + imp_idx.min(1022);
                        self.fetched_css_urls.insert((nid, u.to_string()));
                        external_css.push((imp_ord, u, None, (nid, imp.clone())));
                    }
                }
            }
            inline_sheets.insert(nid, (css_text, Rc::new(sheet)));
        }
        external_css.sort_by_key(|(ord, _, _, _)| *ord);

        let mut rt = JsRuntime::new_document(doc, final_url.clone(), self.http.clone(),
            self.cross_origin_isolated && self.frames.context.is_none());
        rt.begin_autofocus(0);
        rt.set_ast_budget(tab_ast_budget());
        rt.view.cascade.set_cpu_pressure_probe(ferrum_platform::system::cpu_saturated);
        // Fetched ES modules pre-parse on the shared parser pool so the
        // document thread receives ready programs (see vm::send_module_fetch).
        let parse_pool = pool::TabPool::parser();
        rt.set_module_preparse_pool(std::sync::Arc::new(move |job| parse_pool.spawn(job)));
        rt.defer_media_start(self.queue.holding());
        if self.queue.has_frame_loop {
            rt.use_post_frame_intersections();
        }
        rt.popup_sandbox = self.popup_sandbox;
        if !self.host_named_windows.is_empty() {
            rt.set_host_named_windows(&self.host_named_windows);
        }
        let opaque_frame = self.frames.context.as_ref().is_some_and(|ctx| ctx.opaque)
            || self.popup_sandbox.is_some_and(|sb| !sb.allow_same_origin);
        rt.set_js_profiling_allowed(self.js_profiling_allowed && !opaque_frame);
        if self.frames.context.is_none() {
            if let Some(sb) = self.popup_sandbox {
                if !sb.allow_forms {
                    rt.frames.forms_disabled = true;
                }
                if !sb.allow_same_origin {
                    rt.frames.opaque = true;
                    rt.set_global("origin", ferrum_js::value::JsVal::str("null"));
                }
            }
            if let Some(ref name) = self.window_name
                && !name.is_empty()
            {
                ferrum_js::frames::set_window_name(&mut rt, name);
            }
            if let Some((opener_tab_id, opener_nav_gen, popup_id)) = self.opener {
                rt.set_window_opener(opener_tab_id, opener_nav_gen, popup_id);
            }
        }
        if !opaque_frame
            && final_url.scheme == "about"
            && final_url.opaque.as_deref() == Some("blank")
            && let Some(creator_origin) = self.creator_origin.clone()
        {
            rt.frames.inherited_origin = Some(creator_origin.clone());
            rt.set_global("origin", ferrum_js::value::JsVal::str(creator_origin));
        }
        if let Some(waker) = &self.net_waker {
            rt.set_net_waker(Arc::clone(waker));
        }
        rt.frames.host_managed = true;
        rt.set_gpu_video_overlay(self.gpu_video_overlay_enabled);
        rt.initialize_visibility(self.page_visible,self.page_focused);
        // A fresh document runtime starts before any network or script
        // accounting exists; keep the loading slice active from its very
        // first inline script until the next tick measures real progress.
        rt.page_loading = true;
        if self.frames.context.is_none() && !self.frames.is_visual_mirror
            && self.popup_sandbox.is_none() && final_url.is_https()
        {
            rt.connect_gamepads(self.permissions_policy.allows_self("gamepad", &final_url.web_origin()));
        }
        if !self.frames.is_visual_mirror {
            rt.restrict_fullscreen(self.allow_fullscreen);
            let doc_origin = final_url.web_origin();
            rt.restrict_clipboard(
                self.permissions_policy.allows_self("clipboard-read", &doc_origin),
                self.permissions_policy.allows_self("clipboard-write", &doc_origin),
            );
        }
        rt.images.clone_from(&self.images);
        let top = self
            .frames
            .context
            .as_ref()
            .and_then(|ctx| ctx.policy.ancestors.first())
            .unwrap_or(&final_url)
            .clone();
        if !opaque_frame {
            rt.connect_channels(&storage.channels, &top.origin());
        }
        rt.view.sources.set_inline(inline_sheets);
        let nav_doc_log = self
            .net_logs
            .iter()
            .rev()
            .find(|e| matches!(e.kind, NetInitiatorKind::Document | NetInitiatorKind::Iframe));
        rt.navigation_clock(
            self.navigation_started,
            nav_doc_log
                .filter(|_| !opaque_frame)
                .map(|log| (log.duration_ms, log.size_bytes, self.http_version)),
        );
        if !opaque_frame && let Some(log) = nav_doc_log {
            if let Some((timing, status)) = self.navigation_network {
                rt.navigation_network(timing, status);
            }
            rt.navigation_sizes(log.encoded_body_size, log.transfer_size, log.from_cache);
        }
        rt.viewport_size = (self.viewport_w / self.zoom, self.viewport_h / self.zoom);
        rt.dark_mode = self.dark_mode;
        rt.initialize_reduced_motion(self.reduced_motion);
        rt.set_languages(self.language.navigator_languages());
        rt.csp = csp;
        for warning in blocked_script_warnings {
            if rt.console.len() < 512 {
                rt.console.push(ConsoleEntry {
                    level: LogLevel::Warn,
                    text: warning,
                });
            }
        }
        rt.scripting_enabled = self.js_enabled;
        for sid in unstarted_scripts {
            rt.mark_script_unstarted(sid);
        }
        rt.document_base_url = self.resolve_base_url.clone();
        self.initialize_history(&mut rt);
        if !self.frames.is_visual_mirror
            && let Some(old_rt) = self.js.as_ref()
            && let Some(ctx) = self.frames.context.as_mut()
        {
            ctx.frame_name = ferrum_js::frames::window_name(old_rt);
        }
        if !self.frames.is_visual_mirror
            && let Some(context) = &mut self.frames.context
        {
            let new_origin = if context.opaque {
                String::from("null")
            } else {
                final_url.web_origin()
            };
            if let Some(prev) = context.prev_origin.as_deref()
                && (prev == "null" || prev != new_origin)
            {
                context.frame_name = context.attr_name.clone();
            }
            context.prev_origin = Some(new_origin);
            ferrum_js::frames::embedded(
                &mut rt,
                context.policy.ancestors.len().saturating_add(context.extra_depth),
                context.opaque,
                context.no_forms,
                &context.frame_name,
                context.frame_id,
            );
            ferrum_js::frames::set_ancestor_paths(
                &mut rt,
                context.self_path,
                context.parent_path,
                context.grandparent_path,
            );
            ferrum_js::frames::link_parent(&mut rt, &self.frames.parent);
            let effective_origin_url = if matches!(final_url.scheme.as_str(), "http" | "https") {
                Some(final_url.clone())
            } else if !opaque_frame
                && final_url.scheme == "about"
                && final_url.opaque.as_deref() == Some("blank")
            {
                self.creator_origin
                    .as_deref()
                    .and_then(|o| Url::parse(o).ok())
                    .filter(|u| matches!(u.scheme.as_str(), "http" | "https"))
            } else {
                None
            };
            let same_origin_parent = !context.opaque
                && effective_origin_url.as_ref().is_some_and(|eff| {
                    context
                        .policy
                        .ancestors
                        .last()
                        .is_some_and(|p| p.same_origin(eff))
                });
            if same_origin_parent {
                for entry in &mut context.initial_parent_frames {
                    if entry.target == ferrum_js::frames::ChildTarget::SelfWindow {
                        entry.name = context.frame_name.clone();
                    }
                }
            }
            let same_origin_top = !context.opaque
                && effective_origin_url.as_ref().is_some_and(|eff| {
                    context
                        .policy
                        .ancestors
                        .first()
                        .is_some_and(|top| top.same_origin(eff))
                });
            ferrum_js::frames::sync_remote_state(
                &mut rt,
                context.initial_parent_frames.clone(),
                context.initial_top_frames.clone(),
                same_origin_parent,
                same_origin_parent
                    .then(|| context.initial_parent_window_name.clone())
                    .flatten(),
                same_origin_top
                    .then(|| context.initial_top_window_name.clone())
                    .flatten(),
            );
            if let Some(parent_cell) = self.frames.parent.upgrade()
                && let Ok(mut outer) = parent_cell.try_borrow_mut()
            {
                ferrum_js::frames::set_document_with_base(
                    &mut outer,
                    context.frame_id,
                    if same_origin_parent {
                        Some((&rt.doc, &rt.base_url, &rt.document_base_url))
                    } else {
                        None
                    },
                );
                ferrum_js::frames::set_child_frame_name(
                    &mut outer,
                    context.frame_id,
                    if same_origin_parent {
                        Some(context.frame_name.clone())
                    } else {
                        None
                    },
                );
                self.synced_parent_doc_gen = Some(self.nav_generation);
            }
        }
        if !opaque_frame {
            rt.connect_storage(&storage.origin_storage, &self.session_storage, &top);
        }
        rt.debugger.track_sources = true;
        Self::inject_extensions_for_run_at(
            &mut rt,
            &self.url,
            opaque_frame,
            crate::extensions::RunAt::DocumentStart,
        );
        rt.connect_initial_blank_iframes();

        // Start parser-inserted `<link rel="preload">` fetches before stylesheets
        // and scripts so subsequent consumers of the same URL reuse them.
        for (nid, preload_url, as_kind) in preloads {
            let req = Self::build_preload_request(&rt, nid, preload_url.clone(), as_kind, true);
            self.start_preload(nid, preload_url, as_kind, req);
        }

        // Start the stylesheet requests before script evaluation. A parser
        // script waits only for preceding active sheets, never for images
        // or a later link. Archive the document order, not the arrival order.
        for (order_idx, css_url, link_nid, owner) in external_css {
            if self.frames.is_visual_mirror
                && let Some(cached) = self.preserved_mirror_css.get(&css_url.to_string())
                && cached.imports.is_empty()
            {
                let mut copy = cached.as_ref().clone();
                copy.owner = Some(owner.clone());
                copy.scope = rt.doc.shadow_scope(owner.0);
                let rc = Rc::new(copy);
                self.external_stylesheets.push((order_idx, Rc::clone(&rc)));
                rt.view.sources.push_external(order_idx, rc);
                continue;
            }
            if self.js_enabled && Self::blocks_scripts(&rt, owner.0) {
                self.blocking_styles.push((order_idx, owner.0));
            }
            let request = if let Some(link) = link_nid {
                rt.element_request(link, css_url, ferrum_net::ResourceKind::Style, true)
            } else {
                HttpRequest::subresource_get(css_url, &final_url)
            };
            self.spawn_net_task(request, NetResourceKind::Stylesheet { order_idx, link_nid, owner });
        }
        self.preserved_mirror_css.clear();

        let pre_paint_script_deadline = self
            .net_waker
            .as_ref()
            .map(|_| std::time::Instant::now() + std::time::Duration::from_millis(20));
        let mut parser_barriers = 0usize;
        let mut barriers_at_start: Vec<usize> = Vec::with_capacity(scripts.len());
        if self.js_enabled {
            rt.set_ready_state("loading");
            let mut has_blocking_ext = false;
            let mut ran_sync_inline = false;
            let mut queued_through = 0;
            for &(script_nid, _, _, _, _, _, _) in &scripts {
                rt.record_script_prepared(script_nid);
            }
            let mut inline_script_ordinal: u32 = 0;
            for (script_nid, block_kind, ext_opt, inline_code, is_async, is_defer, style_order) in
                scripts
            {
                barriers_at_start.push(parser_barriers);
                // Position among all inline script blocks of the document
                // (synchronous, deferred, module and import map alike), so
                // the cache key stays stable when unrelated blocks change.
                let inline_ordinal = if ext_opt.is_none() {
                    let ordinal = inline_script_ordinal;
                    inline_script_ordinal = inline_script_ordinal.wrapping_add(1);
                    Some(ordinal)
                } else {
                    None
                };
                if block_kind == ferrum_js::ScriptBlockKind::ImportMap {
                    if ext_opt.is_none() && rt.script_can_execute_in_current_doc(script_nid) {
                        rt.register_import_map(&inline_code);
                    }
                    continue;
                }
                if block_kind == ferrum_js::ScriptBlockKind::Module {
                    match ext_opt {
                        Some(Err(())) => {
                            let seq = self.next_script_seq;
                            self.next_script_seq += 1;
                            self.scripts_ready.insert(seq, ReadyScript::Failed(None));
                            if is_async {
                                self.ordered_scripts
                                    .push_back(PendingScript::External { seq, nid: script_nid });
                            } else {
                                self.defer_scripts.push_back((seq, script_nid));
                            }
                        }
                        Some(Ok(u)) => {
                            if rt.queue_module(script_nid, Some(u), &inline_code, !is_async)
                                && !is_async
                            {
                                let seq = self.next_script_seq;
                                self.next_script_seq += 1;
                                self.defer_scripts.push_back((seq, script_nid));
                            }
                        }
                        None => {
                            if rt.queue_module(script_nid, None, &inline_code, !is_async)
                                && !is_async
                            {
                                let seq = self.next_script_seq;
                                self.next_script_seq += 1;
                                self.defer_scripts.push_back((seq, script_nid));
                            }
                        }
                    }
                    continue;
                }
                if !is_async && !is_defer && style_order > queued_through {
                    // Inline @imports occupy the slots immediately after their owner.
                    let through = style_order + 1023;
                    if self
                        .blocking_styles
                        .iter()
                        .any(|&(order, _)| order > queued_through && order <= through)
                    {
                        self.ordered_scripts
                            .push_back(PendingScript::WaitForStyles(through));
                        has_blocking_ext = true;
                    }
                    queued_through = through;
                }
                if !has_blocking_ext
                    && ran_sync_inline
                    && pre_paint_script_deadline.is_some_and(|d| std::time::Instant::now() >= d)
                {
                    has_blocking_ext = true;
                    self.deferred_tick_work = true;
                }
                if let Some(ext_res) = ext_opt {
                    match ext_res {
                        Ok(script_url) => {
                            let request = rt.element_request(
                                script_nid,
                                script_url,
                                ferrum_net::ResourceKind::Script,
                                true,
                            );
                            if is_async {
                                self.spawn_net_task(
                                    request,
                                    NetResourceKind::ExternalScript {
                                        order_id: None,
                                        script_nid,
                                        parser_inserted: true,
                                    },
                                );
                            } else if is_defer {
                                let seq = self.next_script_seq;
                                self.next_script_seq += 1;
                                self.defer_scripts.push_back((seq, script_nid));
                                self.spawn_net_task(
                                    request,
                                    NetResourceKind::ExternalScript {
                                        order_id: Some(seq),
                                        script_nid,
                                        parser_inserted: true,
                                    },
                                );
                            } else {
                                has_blocking_ext = true;
                                let seq = self.next_script_seq;
                                self.next_script_seq += 1;
                                self.ordered_scripts.push_back(PendingScript::External {
                                    seq,
                                    nid: script_nid,
                                });
                                parser_barriers += 1;
                                static_parser_barriers.insert(script_nid);
                                self.spawn_net_task(
                                    request,
                                    NetResourceKind::ExternalScript {
                                        order_id: Some(seq),
                                        script_nid,
                                        parser_inserted: true,
                                    },
                                );
                            }
                        }
                        Err(()) => {
                            let seq = self.next_script_seq;
                            self.next_script_seq += 1;
                            self.scripts_ready.insert(seq, ReadyScript::Failed(None));
                            if is_defer {
                                self.defer_scripts.push_back((seq, script_nid));
                            } else {
                                has_blocking_ext = true;
                                self.ordered_scripts.push_back(PendingScript::External {
                                    seq,
                                    nid: script_nid,
                                });
                                parser_barriers += 1;
                                static_parser_barriers.insert(script_nid);
                            }
                        }
                    }
                } else if !has_blocking_ext && !rt.has_drainable_microtask_checkpoint() {
                    if rt.script_can_execute_in_current_doc(script_nid) {
                        let saved_cs = rt.push_current_script(Some(script_nid));
                        rt.begin_parser_script(script_nid);
                        let _ = rt.eval_script(&inline_code);
                        rt.end_parser_script();
                        rt.pop_current_script(saved_cs);
                    }
                    rt.clear_write_cursor(script_nid);
                    ran_sync_inline = true;
                    if !rt.written_scripts.is_empty() {
                        has_blocking_ext = true;
                        for ws in std::mem::take(&mut rt.written_scripts) {
                            match ws {
                                ferrum_js::vm::PendingWrittenScript::External { node, request } => {
                                    let seq = self.next_script_seq;
                                    self.next_script_seq += 1;
                                    self.ordered_scripts.push_back(PendingScript::External {
                                        seq,
                                        nid: node,
                                    });
                                    parser_barriers += 1;
                                    static_parser_barriers.insert(node);
                                    self.spawn_net_task(
                                        request,
                                        NetResourceKind::ExternalScript {
                                            order_id: Some(seq),
                                            script_nid: node,
                                            parser_inserted: true,
                                        },
                                    );
                                }
                                ferrum_js::vm::PendingWrittenScript::Inline { node, code } => {
                                    self.ordered_scripts.push_back(PendingScript::Inline {
                                        nid: node,
                                        code,
                                        pre_parsed: None,
                                    });
                                    parser_barriers += 1;
                                    static_parser_barriers.insert(node);
                                }
                            }
                        }
                    }
                } else {
                    let ordinal = inline_ordinal.unwrap_or_default();
                    let pre_parsed = if inline_code.len() >= 4096 {
                        let (tx, rx) = mpsc::channel();
                        let src = inline_code.clone();
                        let doc_url = rt.base_url.to_string();
                        let ast_budget = rt.ast_budget();
                        let wake = self.net_waker.clone();
                        let cache_scope = self.resource_cache_scope;
                        let cache_generation =
                            crate::resource_cache::scope_generation(cache_scope);
                        let cache_inline =
                            !self.js_profiling_allowed && self.document_cacheable;
                        pool::TabPool::parser().spawn(move || {
                            let parsed = crate::resource_cache::parse_inline_script(
                                cache_scope,
                                cache_generation,
                                &doc_url,
                                ordinal,
                                cache_inline,
                                &src,
                                ast_budget,
                            );
                            if tx.send(parsed).is_ok() && let Some(wake) = wake {
                                wake();
                            }
                        });
                        Some(rx)
                    } else {
                        None
                    };
                    self.ordered_scripts.push_back(PendingScript::Inline {
                        nid: script_nid,
                        code: inline_code,
                        pre_parsed,
                    });
                    parser_barriers += 1;
                    static_parser_barriers.insert(script_nid);
                }
            }

        }
        for entry in &mut deferred_media_css {
            entry.after_barriers = if entry.after_barriers < barriers_at_start.len() {
                barriers_at_start[entry.after_barriers]
            } else {
                parser_barriers
            };
        }
        self.deferred_media_css = deferred_media_css;
        self.static_parser_barriers = static_parser_barriers;
        self.parser_barriers_done = 0;
        self.pending_barrier_completion = false;

        // With scripting enabled the ordered queue may still contain
        // parser-blocking work, even after the initial paint deadline.
        if !self.js_enabled && let Some(af) = rt.finish_main_autofocus(false) {
            rt.focused_node = Some(af);
            rt.focus_changed = true;
        }

        self.title = rt
            .doc
            .title()
            .or(fallback_title)
            .unwrap_or_else(|| final_url.to_string());

        rt.view.svg_sprites = Rc::clone(&self.svg_sprites);
        self.js = Some(rt);
        self.doc_committed_gen = Some(self.nav_generation);
        if !self.frames.is_visual_mirror
            && let Some(context) = &self.frames.context
            && let Some(rt) = &self.js
            && let Some(parent_cell) = self.frames.parent.upgrade()
            && let Ok(mut outer) = parent_cell.try_borrow_mut()
        {
            ferrum_js::frames::refresh_child(&mut outer, context.frame_id, rt);
        }

        // Concurrent subresource fetches (respecting SameSite cookie policy via `subresource_get`)
        for req in sprite_requests {
            self.spawn_net_task(req, NetResourceKind::SvgSprite);
        }
        // The parser's connect hook queued every `<img>` already; sync scripts
        // executed above may have queued more. Drain once instead of scanning
        // `active_elements` a second time and selecting each image twice.
        let mut image_nodes = Vec::new();
        if let Some(js) = self.js.as_mut() {
            let root = js.doc.root();
            let (pending, overflow) = js.doc.take_pending_images();
            image_nodes.extend(
                pending
                    .into_iter()
                    .filter(|&nid| js.doc.composed_root(nid) == root),
            );
            if overflow {
                for (nid, _) in js.doc.active_elements(self.js_enabled) {
                    if js.doc.as_element(nid).is_some_and(|el| el.tag_name == "img") {
                        image_nodes.push(nid);
                    }
                }
            }
            // Script attribute changes (`new Image().src`, `img.setAttribute`)
            // are merged before deduplication and selected once.
            image_nodes.extend(js.changed_images());
        }
        image_nodes.sort_unstable();
        image_nodes.dedup();
        self.select_images(image_nodes);
        self.sync_rendered_image_animations(std::time::Instant::now());
        for (raw_src, img_url) in image_urls.into_iter().take(128) {
            let mut req = HttpRequest::subresource_get(img_url, &final_url);
            req.headers.push((
                String::from("Accept"),
                String::from("image/webp,image/png,image/jpeg,image/gif,image/svg+xml,image/*;q=0.8,*/*;q=0.5"),
            ));
            self.spawn_net_task(req, NetResourceKind::Image { raw_src });
        }
        if self.frames.context.is_none() && matches!(final_url.scheme.as_str(), "http" | "https") {
            let fav = favicon_url.or_else(|| final_url.join("/favicon.ico").ok());
            if let Some(fu) = fav {
                self.spawn_net_task(
                    HttpRequest::subresource_get(fu, &final_url),
                    NetResourceKind::Favicon,
                );
            }
        }

        self.discover_frames(storage);
        let _ = self.sync_focus_from_js();
        let mut defer_after_install = self.deferred_tick_work;
        if self.js_enabled {
            self.flush_ordered_scripts_budgeted(pre_paint_script_deadline);
            defer_after_install |= self.deferred_tick_work || !self.ordered_scripts.is_empty();
            self.spawn_pending_dynamic_scripts();
        }
        self.spawn_deferred_media_css();
        if self.frames.context.is_none() {
            if let Some(renderer)=&self.http.renderer{
                let title:String=self.title.chars().take(4096).collect();
                let _=renderer.peer.request::<bool>(ferrum_platform::ipc::Service::Visit,&(renderer.document,title,self.url.clone()));
            }else{
                storage.record_visit(&self.title, &self.url.to_string());
            }
        }
        self.pending_fragment = final_url.fragment.clone();

        self.video_only_nodes.clear();
        self.deferred_tick_work = defer_after_install;
        self.layout_deferrable = false;
        self.needs_style_and_layout = true;
        self.needs_repaint = true;
    }

    /// Polls network workers and ticks JS timers / 60 FPS `requestAnimationFrame` + GC + Storage sync.
    pub fn tick(&mut self, storage: &mut BrowserStorage) -> TabAction {
        if self.worker.is_some() {return self.poll_worker();}
        self.refresh_progress_animation();
        let mut action = TabAction::None;
        let tick_start = std::time::Instant::now();
        self.deferred_tick_work = false;
        // While the document is still loading, JS drains run on a finite
        // slice (see JsRuntime::page_loading) so paint and input keep
        // getting serviced between portions. Script initialization counts
        // as loading too: the last network response can leave ordered,
        // deferred or yielded-checkpoint work outstanding, and that
        // checkpoint must not run unbounded before its next slice.
        let loading = self.is_loading()
            || !self.ordered_scripts.is_empty()
            || !self.defer_scripts.is_empty()
            || self
                .js
                .as_ref()
                .is_some_and(JsRuntime::has_drainable_microtask_checkpoint);
        if let Some(js) = &mut self.js {
            js.page_loading = loading;
            self.frames.with_children(js, |rt| rt.page_loading = loading);
        }
        self.start_painted_media();
        let playing_media = self.has_playing_media();
        let image_anim_changed = self.advance_animated_images();

        // Fast video-frame preemption: when a fresh decoded video frame is already
        // ready AND general JS/hydration ran very recently, present the video frame
        // immediately (<0.1 ms) and defer further hydration to the next tick so
        // YouTube hydration never stalls video playback.
        if playing_media
            && self.layout.is_some()
            && self
                .last_full_js_tick_at
                .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(32))
            && self.js.as_ref().is_some_and(JsRuntime::has_pending_video_frame)
        {
            let can_defer = self.can_defer_hydration_layout();
            let mut bump_epoch = false;
            let mut dom_mutated = false;
            if let Some(js) = &mut self.js {
                let was_dirty = self.needs_repaint
                    || image_anim_changed
                    || (self.needs_style_and_layout && !can_defer)
                    || self.hover_style_dirty
                    || js.dom_mutated
                    || js.focus_changed
                    || js.pending_scroll.is_some()
                    || !js.view.pending_elements.is_empty();
                let media_ran = if self.frames.is_visual_mirror {
                    false
                } else {
                    js.tick_media_only()
                };
                let canvas_changed = std::mem::take(&mut js.canvas_dirty);
                let dirty_media = js.take_dirty_media_nodes();
                let all_main_media = dirty_media
                    .iter()
                    .all(|&n| js.doc.nodes.get(n.0).is_some_and(|node| node.owner_doc == js.doc.root()));
                if !dirty_media.is_empty()
                    && all_main_media
                    && !was_dirty
                    && !canvas_changed
                    && !js.dom_mutated
                    && !js.focus_changed
                    && js.pending_scroll.is_none()
                    && js.view.pending_elements.is_empty()
                {
                    for nid in dirty_media {
                        if !self.video_only_nodes.contains(&nid) {
                            self.video_only_nodes.push(nid);
                        }
                    }
                    self.needs_repaint = true;
                } else if canvas_changed || media_ran || !dirty_media.is_empty() {
                    self.video_only_nodes.clear();
                    bump_epoch = true;
                    self.needs_repaint = true;
                }
                if std::mem::take(&mut js.dom_mutated) {
                    dom_mutated = true;
                    if !self.needs_style_and_layout {
                        self.layout_deferrable = true;
                    }
                    self.needs_style_and_layout = true;
                    self.video_only_nodes.clear();
                    self.needs_repaint = true;
                }
            }
            if dom_mutated {
                self.sync_rendered_image_animations(std::time::Instant::now());
            }
            if bump_epoch {
                self.bump_paint_epoch();
            }
            self.deferred_tick_work = true;
            return TabAction::None;
        }

        let net_budget_ms: Option<u128> = if playing_media && self.layout.is_some() {
            Some(6)
        } else if playing_media {
            Some(16)
        } else if self.layout.is_some() {
            Some(32)
        } else if self.net_waker.is_some() {
            // Cap pre-first-paint synchronous script/net drain in interactive desktop
            // tabs so above-the-fold layout and first paint never stall behind long
            // ordered script queues.
            Some(20)
        } else {
            None
        };
        let script_deadline =
            net_budget_ms.map(|ms| tick_start + std::time::Duration::from_millis(ms as u64));

        let recent_scroll = self
            .wheel_retest_after
            .is_some_and(|deadline| std::time::Instant::now() < deadline);
        if self
            .wheel_retest_after
            .is_none_or(|deadline| std::time::Instant::now() >= deadline)
        {
            self.wheel_retest_after = None;
            self.retest_pointer();
        }
        self.drain_net_rx(storage, tick_start, net_budget_ms, script_deadline, &mut action);
        self.tick_after_net(
            storage,
            script_deadline,
            recent_scroll,
            playing_media,
            image_anim_changed,
            action,
        )
    }

    fn drain_net_rx(
        &mut self,
        storage: &mut BrowserStorage,
        tick_start: std::time::Instant,
        net_budget_ms: Option<u128>,
        script_deadline: Option<std::time::Instant>,
        action: &mut TabAction,
    ) {
        // 1. Drain completed background network tasks (time-sliced once first layout or media is active)
        // Hard per-pass caps keep a burst of completed downloads from
        // monopolizing the tick before the first layout or media gives the
        // loop its own budget. The remainder stays queued in the channel
        // and a raised `deferred_tick_work` brings the next pass to it, so
        // paint and input are serviced between portions.
        let mut drained_messages = 0usize;
        let mut drained_body_bytes = 0usize;
        while let Ok(msg) = self.rx.try_recv() {
            if ferrum_js::Interrupt::requested() {
                break;
            }
            if msg.generation != self.fetch_generation {
                continue;
            }
            drained_messages += 1;
            drained_body_bytes += msg.result.as_ref().map_or(0, |r| r.body.len());
            if matches!(msg.kind, NetResourceKind::Preload { .. }) {
                self.pending_preload_requests = self.pending_preload_requests.saturating_sub(1);
            } else {
                self.pending_requests = self.pending_requests.saturating_sub(1);
                if matches!(msg.kind, NetResourceKind::Stylesheet { .. }) {
                    self.pending_css_requests = self.pending_css_requests.saturating_sub(1);
                }
            }
            if !msg.from_preload {
                self.queue.finished(&msg.kind);
                self.active_downloads = self.active_downloads.saturating_sub(1);
            }
            self.pump_network();

            if let (Some(js), Ok(resp)) = (&mut self.js,&msg.result) {
                let initiator=match &msg.kind {
                    NetResourceKind::ExternalScript{..}=>Some("script"),
                    NetResourceKind::Stylesheet{..}|NetResourceKind::Preload{..}=>Some("link"),
                    NetResourceKind::Image{..}|NetResourceKind::SvgSprite=>Some("img"),
                    NetResourceKind::WebFont=>Some("css"),
                    _=>None,
                };
                if let Some(ty)=initiator {js.record_resource(&msg.req_url,resp,ty);}
            }
            match (msg.kind, msg.result) {
                (NetResourceKind::MainDocument, Ok(resp)) => {
                    if let Some(context) = &self.frames.context
                        && (!context.policy.check_response(&resp)
                            || resp.header("content-disposition").is_some_and(|v| v.to_ascii_lowercase().contains("attachment")))
                    {
                        let frame_id = context.frame_id;
                        self.finish_net_log_ok(msg.req_id, &msg.req_method, &resp);
                        self.frames.denied = true;
                        if self.frames.context.is_none() {
            self.owned_popup_ids.clear();
        }
        self.js = None;
                        self.doc_committed_gen = None;
                        self.synced_parent_doc_gen = None;
                        if !self.frames.is_visual_mirror
                            && let Some(parent_cell) = self.frames.parent.upgrade()
                            && let Ok(mut outer) = parent_cell.try_borrow_mut()
                        {
                            ferrum_js::frames::set_document(&mut outer, frame_id, None);
                        }
                        self.needs_repaint = true;
                        continue;
                    }
                    self.finish_net_log_ok(msg.req_id, &msg.req_method, &resp);
                    self.tls_info = resp.tls_info.clone();
                    self.http_version = resp.version;
                    self.navigation_network = Some((resp.timing, resp.status));
                    self.loaded_from_cache = resp.from_cache;
                    // `Cache-Control: no-store` forbids retaining the document
                    // for the back/forward page cache, like Chrome. Inspect
                    // every `Cache-Control` field because repeated fields are
                    // preserved by the parsers. Store it on the pending
                    // navigation; `install_document` commits it.
                    self.navigation_no_store = resp.cache_control_no_store();
                    let final_url = resp.final_url.clone();
                    let doc_origin = final_url.web_origin();
                    let mut policy = if let Some(ctx) = &self.frames.context {
                        ferrum_js::fullscreen::PermissionsPolicy::inherit_for_iframe(
                            &ctx.parent_permissions,
                            &ctx.parent_origin,
                            ctx.container_allow.as_deref(),
                            ctx.container_allow_fullscreen,
                            ctx.src_origin.as_deref(),
                            &doc_origin,
                            ctx.opaque,
                        )
                    } else {
                        ferrum_js::fullscreen::PermissionsPolicy::default()
                    };
                    for (_, v) in resp
                        .headers
                        .iter()
                        .filter(|(k, _)| k.eq_ignore_ascii_case("Permissions-Policy"))
                    {
                        policy.apply_header(v);
                    }
                    self.allow_fullscreen = policy.allows_self("fullscreen", &doc_origin);
                    self.http.embedder_policy = ferrum_net::EmbedderPolicy::from_response(&resp);
                    self.cross_origin_isolated = self.frames.context.is_none()
                        && resp.requests_isolated_group()
                        && policy.allows_self("cross-origin-isolated", &doc_origin);
                    self.js_profiling_allowed = resp.allows_js_profiling();
                    // A document response marked `no-store`/`private`, or fetched
                    // with `cache_mode: no-store`/credentials, must not seed the
                    // shared processed cache through its inline scripts either.
                    self.document_cacheable = !msg.no_store
                        && crate::resource_cache::document_allows_processed_cache(&resp);
                    self.permissions_policy = policy;
                    self.http.referrer_policy = resp.header("referrer-policy")
                        .and_then(ferrum_net::ReferrerPolicy::parse)
                        .unwrap_or_default();
                    // Check for `Content-Disposition: attachment` download!
                    if let Some(cd) = resp.header("content-disposition")
                        && let Some(fname) = extract_attachment_filename(cd, &final_url)
                    {
                        #[cfg(windows)]
                        let record=if let Some(renderer)=&self.http.renderer{
                            renderer.peer.request(ferrum_platform::ipc::Service::Attachment,&renderer.document).ok().flatten()
                        }else{
                            storage.save_download(&fname,&final_url.to_string(),&resp.body)
                        };
                        #[cfg(not(windows))]
                        let record=storage.save_download(&fname,&final_url.to_string(),&resp.body);
                        if let Some(rec)=record {
                            let dl_html = generate_download_complete_page(
                                &rec.filename,
                                rec.size_bytes,
                                &rec.saved_rel_path,
                                self.dark_mode,
                                self.language,
                            );
                            self.install_html_document(final_url, dl_html, None, None, storage);
                        } else {
                            // An attachment must never execute as a web page
                            // when writing it to disk was denied or failed.
                            let html = generate_download_failed_page(self.dark_mode, self.language);
                            self.install_html_document(final_url, html, None, None, storage);
                        }
                        *action = TabAction::TitleOrUrlChanged;
                        continue;
                    }

                    let ctype = resp.content_type().unwrap_or("").to_ascii_lowercase();
                    let mime = ctype.split(';').next().unwrap_or("").trim();
                    if matches!(mime, "text/xml" | "application/xml") || mime.ends_with("+xml") {
                        // Validate the original bytes before executing any XML scripts.
                        let mut doc = ferrum_html::parse_xml_strict(&resp.body).unwrap_or_else(|error| {
                            let mut doc = Document::new();
                            let element = doc.create_element_ns(None, "parsererror", Vec::new());
                            let text = doc.create_text(&error);
                            doc.append_child(element, text);
                            doc.append_child(doc.root(), element);
                            doc
                        });
                        let url_str = final_url.to_string();
                        let wrapper_kind = if mime == "application/xhtml+xml" {
                            ferrum_html::DocWrapperKind::PlainDocument
                        } else {
                            ferrum_html::DocWrapperKind::XmlDocument
                        };
                        doc.set_doc_meta(doc.root(), mime, &url_str, false, wrapper_kind);
                        self.install_document(final_url, resp.text(), doc, None, resp.csp, storage);
                    } else if mime == "application/pdf" {
                        let u_str = final_url.to_string();
                        match crate::pdf::PdfDocument::parse(&resp.body) {
                            Ok(pdf) => {
                                let mut fonts = FontSystem::new();
                                let html = crate::pdf::build_viewer_html(
                                    &pdf,
                                    &u_str,
                                    0,
                                    1.0,
                                    self.dark_mode,
                                    &mut fonts,
                                )
                                .unwrap_or_else(|e| {
                                    crate::pdf::build_error_html(&u_str, &e, self.dark_mode)
                                });
                                let title = pdf.title.clone();
                                self.pdf_doc = Some((u_str, pdf, 0, 1.0));
                                self.install_html_document(final_url, html, title, resp.csp, storage);
                            }
                            Err(err) => {
                                self.pdf_doc = None;
                                let html = crate::pdf::build_error_html(&u_str, &err, self.dark_mode);
                                self.install_html_document(
                                    final_url,
                                    html,
                                    Some(String::from("PDF Error")),
                                    resp.csp,
                                    storage,
                                );
                            }
                        }
                    } else if mime.starts_with("image/") {
                        if let Ok(mut img) = decode_image_resource(&resp.body) {
                            let u_str = final_url.to_string();
                            self.register_image_resource(&mut img);
                            self.images_layout_revision = self.images_layout_revision.wrapping_add(1);
                            self.images.insert(u_str.clone(), img);
                            let u_str = crate::pages::escape_html(&u_str);
                            let html = format!(
                                "<html><body style=\"margin:0;display:flex;justify-content:center;align-items:center;background:#0f1117;min-height:100vh;\"><img src=\"{u_str}\"></body></html>"
                            );
                            self.install_html_document(final_url, html, None, resp.csp, storage);
                        } else {
                            let html = generate_image_error_page(self.dark_mode, self.language);
                            self.install_html_document(final_url, html, None, resp.csp, storage);
                        }
                    } else {
                        let html = if ctype.starts_with("text/plain") || ctype.starts_with("application/json")
                            || ctype.starts_with("text/javascript") || ctype.starts_with("application/javascript")
                            || ctype.starts_with("text/css")
                        {
                            format!("<!doctype html><meta charset=utf-8><pre style='white-space:pre-wrap'>{}</pre>",
                                crate::pages::escape_html(&resp.text()))
                        } else { resp.text() };
                        self.install_html_document(final_url, html, None, resp.csp, storage);
                    }
                    *action = TabAction::TitleOrUrlChanged;
                }
                (NetResourceKind::MainDocument, Err(err)) => {
                    if let Some(context) = &self.frames.context {
                        let frame_id = context.frame_id;
                        self.finish_net_log_err(
                            msg.req_id,
                            msg.started_at,
                            &msg.req_method,
                            &msg.req_url,
                            &err,
                            false,
                        );
                        self.frames.denied = true;
                        if self.frames.context.is_none() {
            self.owned_popup_ids.clear();
        }
        self.js = None;
                        self.doc_committed_gen = None;
                        self.synced_parent_doc_gen = None;
                        if !self.frames.is_visual_mirror
                            && let Some(parent_cell) = self.frames.parent.upgrade()
                            && let Ok(mut outer) = parent_cell.try_borrow_mut()
                        {
                            ferrum_js::frames::set_document(&mut outer, frame_id, None);
                        }
                        self.needs_repaint = true;
                        continue;
                    }
                    self.finish_net_log_err(
                        msg.req_id,
                        msg.started_at,
                        &msg.req_method,
                        &msg.req_url,
                        "error",
                        false,
                    );
                    let err_html =
                        generate_error_page(&msg.req_url, &err, self.dark_mode, self.language);
                    let u = self.url.clone();
                    self.install_html_document(
                        u,
                        err_html,
                        Some(self.language.strings().tab_load_error_title.to_owned()),
                        None,
                        storage,
                    );
                    *action = TabAction::TitleOrUrlChanged;
                }
                (NetResourceKind::ViewSourceDocument { original_url }, Ok(resp)) => {
                    self.finish_net_log_ok(msg.req_id, &msg.req_method, &resp);
                    let raw = resp.text();
                    let vs_html =
                        generate_view_source_page(&original_url, &raw, self.dark_mode, self.language);
                    let u = self.url.clone();
                    self.install_html_document(
                        u,
                        vs_html,
                        Some(format!("view-source:{original_url}")),
                        None,
                        storage,
                    );
                    *action = TabAction::TitleOrUrlChanged;
                }
                (NetResourceKind::ViewSourceDocument { original_url }, Err(err)) => {
                    self.finish_net_log_err(
                        msg.req_id,
                        msg.started_at,
                        &msg.req_method,
                        &msg.req_url,
                        &err,
                        false,
                    );
                    let err_html =
                        generate_error_page(&original_url, &err, self.dark_mode, self.language);
                    let u = self.url.clone();
                    self.install_html_document(u, err_html, None, None, storage);
                }
                (NetResourceKind::Stylesheet { order_idx, link_nid,owner }, css_res) => {
                    if let Some(index) = self.blocking_styles.iter()
                        .position(|&slot| slot == (order_idx, owner.0))
                    {
                        self.blocking_styles.swap_remove(index);
                    }
                    let mut loaded_ok = false;
                    let pre_sheet = msg.stylesheet;
                    match css_res {
                        Ok(resp) => {
                            self.finish_net_log_ok(msg.req_id, &msg.req_method, &resp);
                            if Self::css_response_allowed(&resp) {
                                let cache_scope = self.resource_cache_scope;
                                let cache_generation =
                                    crate::resource_cache::scope_generation(cache_scope);
                                let cacheable = !msg.no_store
                                    && crate::resource_cache::response_cacheable(&resp);
                                let mut sheet = pre_sheet.unwrap_or_else(|| {
                                    parse_stylesheet_for_response(
                                        &resp,
                                        cache_scope,
                                        cache_generation,
                                        cacheable,
                                    )
                                });
                                sheet.scope = self.js.as_ref().and_then(|js| js.doc.shadow_scope(owner.0));
                                sheet.owner = Some(owner);
                                self.external_stylesheets.push((order_idx, Rc::new(sheet)));
                                self.external_stylesheets.sort_by_key(|(ord, _)| *ord);
                                if let Some(js)=&mut self.js {
                                    js.view.sources.set_external(&self.external_stylesheets);
                                    js.view.invalidate();
                                }
                                self.layout_deferrable = false;
                                self.needs_style_and_layout = true;
                                self.video_only_nodes.clear();
                                self.bump_paint_epoch();
                                self.needs_repaint = true;
                                loaded_ok = true;
                            }
                        }
                        Err(err) => self.finish_net_log_err(
                            msg.req_id,
                            msg.started_at,
                            &msg.req_method,
                            &msg.req_url,
                            &err,
                            true,
                        ),
                    }
                    if self.js_enabled
                        && let Some(lnid) = link_nid
                        && let Some(js) = &mut self.js
                    {
                        let _ = dispatch_dom_event(
                            js,
                            Some(lnid),
                            DomEventInit {
                                event_type: String::from(if loaded_ok { "load" } else { "error" }),
                                bubbles: false,
                                ..Default::default()
                            },
                        );
                        if js.dom_mutated {
                            self.needs_style_and_layout = true;
                            self.video_only_nodes.clear();
                            self.bump_paint_epoch();
                            self.needs_repaint = true;
                        }
                    }
                }
                (
                    NetResourceKind::ExternalScript {
                        order_id,
                        script_nid,
                        parser_inserted,
                    },
                    script_res,
                ) => {
                    let pre_parsed = msg.parsed_script;
                    let ready_script = match script_res {
                        Ok(resp) => {
                            self.finish_net_log_ok(msg.req_id, &msg.req_method, &resp);
                            if Self::script_response_allowed(&resp) {
                                match pre_parsed {
                                    Some(parsed) => ReadyScript::PreParsed(parsed, resp.origin_tainted),
                                    None => ReadyScript::Source {
                                        code: resp.text(),
                                        url: resp.final_url.to_string(),
                                        muted: resp.origin_tainted,
                                    },
                                }
                            } else {
                                let detail = if (400..600).contains(&resp.status) {
                                    format!(
                                        "Failed to load script (HTTP {}): {}",
                                        resp.status, resp.final_url
                                    )
                                } else {
                                    format!(
                                        "Blocked script response (HTTP {}, MIME '{}'): {}",
                                        resp.status,
                                        resp.content_type().unwrap_or(""),
                                        resp.final_url
                                    )
                                };
                                ReadyScript::Failed(Some(detail))
                            }
                        }
                        Err(err) => {
                            self.finish_net_log_err(
                                msg.req_id,
                                msg.started_at,
                                &msg.req_method,
                                &msg.req_url,
                                &err,
                                true,
                            );
                            ReadyScript::Failed(Some(format!(
                                "Failed to load script ({err}): {}",
                                msg.req_url
                            )))
                        }
                    };
                    if self.js_enabled {
                        if let Some(seq) = order_id {
                            self.scripts_ready.insert(seq, ready_script);
                            self.flush_ordered_scripts_budgeted(script_deadline);
                            self.spawn_pending_dynamic_scripts();
                        } else if let Some(js) = &mut self.js
                            && (js.has_drainable_microtask_checkpoint()
                                || (parser_inserted && !self.ordered_scripts.is_empty()))
                        {
                            // A ready parser-inserted async script must not
                            // overtake the previous script's pending Promise
                            // jobs from a bounded checkpoint, nor the
                            // parser-inserted scripts queued ahead of it.
                            // WHATWG HTML "prepare the script element" blocks
                            // the parser on inline scripts while "style sheets
                            // that are blocking scripts" exist, so a compliant
                            // parser only creates later async elements after
                            // those inline scripts executed; the tokenizer here
                            // runs ahead, so the delivery waits for the queue
                            // to drain instead. Dynamically inserted unordered
                            // scripts only observe the checkpoint gate.
                            self.pending_async_scripts.push(DeferredAsyncScript {
                                nid: script_nid,
                                ready: ready_script,
                                parser_inserted,
                            });
                            self.deferred_tick_work = true;
                        } else if let Some(js) = &mut self.js {
                            Self::run_external_script(js, script_nid, ready_script, false);
                            let mut script_visual = false;
                            if js.focus_changed {
                                js.focus_changed = false;
                                self.interaction.focused = js.focused_node_in_main_realm();
                                script_visual = true;
                            }
                            if js.dom_mutated {
                                script_visual = true;
                            }
                            if script_visual {
                                self.needs_style_and_layout = true;
                                self.video_only_nodes.clear();
                                self.bump_paint_epoch();
                                self.needs_repaint = true;
                            }
                            self.spawn_pending_dynamic_scripts();
                        }
                    }
                }
                (NetResourceKind::Preload { key, integrity }, res) => {
                    let (ok, resp_body, failed_res) = match res {
                        Ok(resp) => {
                            self.finish_net_log_ok(msg.req_id, &msg.req_method, &resp);
                            let ok = (200..300).contains(&resp.status);
                            let resp_body = ok.then(|| resp.body.clone());
                            let failed_res = (!ok).then(|| Ok(resp.clone()));
                            if ok || integrity.is_empty() {
                                self.preloaded_resources.insert(
                                    key.clone(),
                                    PreloadedResource {
                                        response: Some(resp),
                                        stylesheet: msg.stylesheet,
                                        decoded_image: msg.decoded,
                                        decoded_font: msg.font,
                                        parsed_script: msg.parsed_script,
                                        ok,
                                        no_store: msg.no_store,
                                    },
                                );
                            }
                            (ok, resp_body, failed_res)
                        }
                        Err(err) => {
                            self.finish_net_log_err(
                                msg.req_id,
                                msg.started_at,
                                &msg.req_method,
                                &msg.req_url,
                                &err,
                                true,
                            );
                            // Do not poison the preload cache with integrity-specific failures;
                            // another link or consumer with different integrity metadata must fetch independently.
                            if integrity.is_empty() {
                                self.preloaded_resources.insert(
                                    key.clone(),
                                    PreloadedResource {
                                        response: None,
                                        stylesheet: None,
                                        decoded_image: None,
                                        decoded_font: None,
                                        parsed_script: None,
                                        ok: false,
                                        no_store: msg.no_store,
                                    },
                                );
                            }
                            (false, None, Some(Err(err)))
                        }
                    };
                    let waiters = self.in_flight_preloads.remove(&key).unwrap_or_default();
                    let consumers = self.preload_consumers.remove(&key).unwrap_or_default();
                    let mut retry_waiters: Vec<(NodeId, HttpRequest)> = Vec::new();
                    if self.js_enabled && let Some(js) = &mut self.js {
                        for (lnid, waiter_req) in waiters {
                            if ferrum_js::Interrupt::requested() {
                                break;
                            }
                            // Suppress completion events for superseded preload operations
                            // (e.g. `href`, `as`, `crossorigin`, or `rel` changed while in flight).
                            if self.preload_links.get(&lnid) != Some(&key) {
                                continue;
                            }
                            if !ok && waiter_req.integrity != integrity {
                                // This waiter had different integrity metadata than the failed preload;
                                // retry it independently rather than propagating an inapplicable SRI error.
                                retry_waiters.push((lnid, waiter_req));
                                continue;
                            }
                            let waiter_ok = ok
                                && (waiter_req.integrity.is_empty()
                                    || resp_body.as_deref().is_some_and(|b| {
                                        ferrum_net::verify_integrity(&waiter_req.integrity, b)
                                    }));
                            let ev = if waiter_ok { "load" } else { "error" };
                            let _ = dispatch_dom_event(
                                js,
                                Some(lnid),
                                DomEventInit {
                                    event_type: String::from(ev),
                                    bubbles: false,
                                    cancelable: false,
                                    ..Default::default()
                                },
                            );
                            if js.dom_mutated {
                                self.needs_style_and_layout = true;
                                self.video_only_nodes.clear();
                                self.needs_repaint = true;
                            }
                        }
                    }
                    for (lnid, waiter_req) in retry_waiters {
                        let url = waiter_req.url.clone();
                        self.start_preload(lnid, url, key.as_kind, waiter_req);
                    }
                    for (req, consumer_kind) in consumers {
                        self.pending_requests = self.pending_requests.saturating_sub(1);
                        if ok || req.integrity != integrity {
                            // Either reuse the succeeded preload (with consumer's own integrity/policy checks)
                            // or retry independently when the preload failed with different integrity metadata.
                            self.spawn_net_task(req, consumer_kind);
                        } else if let Some(ref res) = failed_res {
                            let no_store = request_blocks_processed_cache(&req);
                            self.enqueue_cached_net_msg(
                                req.method,
                                req.url.to_string(),
                                consumer_kind,
                                res.clone(),
                                None,
                                None,
                                None,
                                None,
                                no_store,
                            );
                        }
                    }
                }
                (NetResourceKind::SvgSprite, result) => match result {
                    Ok(resp) => {
                        self.finish_net_log_ok(msg.req_id, &msg.req_method, &resp);
                        if resp.status == 200 && resp.final_url.same_origin(&self.url)
                            && resp.content_type().is_some_and(|v| {
                                v.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("image/svg+xml")
                            })
                        {
                            if let Some(js) = &mut self.js {
                                js.view.svg_sprites = Rc::default();
                            }
                            let inserted =
                                Rc::make_mut(&mut self.svg_sprites).insert(&msg.req_url, &resp.body);
                            if let Some(js) = &mut self.js {
                                js.view.svg_sprites = Rc::clone(&self.svg_sprites);
                            }
                            if inserted {
                                self.svg_cache.clear();
                                self.svg_cache_fingerprints.clear();
                                self.pointer.request_retest();
                                self.video_only_nodes.clear();
                                self.bump_paint_epoch();
                                self.needs_repaint = true;
                            }
                        }
                    }
                    Err(err) => self.finish_net_log_err(
                        msg.req_id,
                        msg.started_at,
                        &msg.req_method,
                        &msg.req_url,
                        &err,
                        true,
                    ),
                },
                (NetResourceKind::Image { raw_src }, img_res) => {
                    match img_res {
                        Ok(resp) => {
                            self.finish_net_log_ok(msg.req_id, &msg.req_method, &resp);
                            // Match Chromium/Firefox: never emit DevTools Console warnings for
                            // HTTP 2xx/3xx image decode failures (e.g. non-image tracking pixels)
                            // or detached `new Image()` probe requests. Full status/MIME/bytes
                            // stay visible in DevTools Network and DOM `error` still dispatches.
                            if resp.status >= 400
                                && !self.is_detached_only_image_probe(&raw_src)
                                && let Some(js) = &mut self.js
                                && js.console.len() < 512
                            {
                                js.console.push(ConsoleEntry {
                                    level: LogLevel::Warn,
                                    text: format!(
                                        "Image failed ({}): HTTP {}, type={:?}, {} B",
                                        resp.final_url,
                                        resp.status,
                                        resp.content_type(),
                                        resp.body.len()
                                    ),
                                });
                            }
                        }
                        Err(err) => self.finish_net_log_err(
                            msg.req_id,
                            msg.started_at,
                            &msg.req_method,
                            &msg.req_url,
                            &err,
                            true,
                        ),
                    }
                    self.decoded_image(raw_src, msg.decoded);
                }
                (NetResourceKind::WebFont, response) => {
                    match response {
                        Ok(resp) => self.finish_net_log_ok(msg.req_id, &msg.req_method, &resp),
                        Err(err) => self.finish_net_log_err(
                            msg.req_id,
                            msg.started_at,
                            &msg.req_method,
                            &msg.req_url,
                            &err,
                            true,
                        ),
                    }
                    let allow_coalesce = self.net_waker.is_some();
                    let flush_now = if let Some(js) = &mut self.js {
                        self.font_set
                            .finish(&msg.req_url, msg.font, js, allow_coalesce)
                    } else {
                        false
                    };
                    if flush_now {
                        self.layout_deferrable = false;
                        self.needs_style_and_layout = true;
                        self.video_only_nodes.clear();
                        self.bump_paint_epoch();
                        self.needs_repaint = true;
                    } else if self.font_set.has_coalesced_ready() {
                        self.deferred_tick_work = true;
                    }
                }
                (NetResourceKind::Favicon, Ok(resp)) => {
                    self.finish_net_log_ok(msg.req_id, &msg.req_method, &resp);
                    if resp.status < 400 {
                        if let Some(img) = msg.favicon.or_else(|| decode_image(&resp.body).ok()) {
                            self.favicon = Some(img);
                            self.needs_repaint = true;
                        }
                    }
                }
                (NetResourceKind::Favicon, Err(err)) => {
                    self.finish_net_log_err(
                        msg.req_id,
                        msg.started_at,
                        &msg.req_method,
                        &msg.req_url,
                        &err,
                        false,
                    );
                }
            }
            if ferrum_js::Interrupt::requested() || ferrum_js::Interrupt::yield_requested() {
                break;
            }
            if let Some(limit_ms) = net_budget_ms
                && tick_start.elapsed().as_millis() >= limit_ms
            {
                self.deferred_tick_work = true;
                break;
            }
            // A pre-layout burst has no net budget of its own yet; cap it
            // by message count, body bytes and wall time so a huge batch
            // of small completed files cannot stall the tick.
            if drained_messages >= NET_DRAIN_MAX_MESSAGES
                || drained_body_bytes >= NET_DRAIN_MAX_BODY_BYTES
                || (net_budget_ms.is_none()
                    && tick_start.elapsed().as_millis() >= NET_DRAIN_MAX_MS)
            {
                self.deferred_tick_work = true;
                break;
            }
        }
    }

    fn tick_after_net(
        &mut self,
        storage: &mut BrowserStorage,
        script_deadline: Option<std::time::Instant>,
        recent_scroll: bool,
        playing_media: bool,
        image_anim_changed: bool,
        mut action: TabAction,
    ) -> TabAction {
        if ferrum_js::Interrupt::requested() {
            return action;
        }
        // Deferred ready async scripts run once the checkpoint that
        // deferred them settles; each entry rechecks, because an earlier
        // script's bounded slice can leave new jobs pending, and the
        // script deadline bounds the replay like the ordered queue.
        let mut replayed = false;
        while !self.pending_async_scripts.is_empty()
            && !ferrum_js::Interrupt::requested()
        {
            if self
                .js
                .as_ref()
                .is_some_and(JsRuntime::has_drainable_microtask_checkpoint)
            {
                self.deferred_tick_work = true;
                break;
            }
            // Parser-inserted entries execute only after the scripts queued
            // ahead of them (inline scripts waiting on blocking style
            // sheets, blocking external scripts); the flush below this
            // drains the queue, so do not raise `deferred_tick_work` here.
            // Dynamic entries skip this gate, so a blocked parser entry must
            // not hold them back: pick the first entry this pass may run.
            let blocked_parser_front = self
                .pending_async_scripts
                .first()
                .is_some_and(|entry| entry.parser_inserted)
                && !self.ordered_scripts.is_empty();
            let index = if blocked_parser_front {
                match self
                    .pending_async_scripts
                    .iter()
                    .position(|entry| !entry.parser_inserted)
                {
                    Some(i) => i,
                    None => break,
                }
            } else {
                0
            };
            if replayed && script_deadline.is_some_and(|d| std::time::Instant::now() >= d) {
                self.deferred_tick_work = true;
                break;
            }
            let Some(js) = &mut self.js else {
                self.pending_async_scripts.clear();
                break;
            };
            let entry = self.pending_async_scripts.remove(index);
            Self::run_external_script(js, entry.nid, entry.ready, false);
            replayed = true;
        }
        if self.font_set.take_coalesced_flush(std::time::Instant::now()) {
            self.layout_deferrable = false;
            self.needs_style_and_layout = true;
            self.video_only_nodes.clear();
            self.bump_paint_epoch();
            self.needs_repaint = true;
        }
        self.nearby_images();
        self.drain_pending_link_events();
        self.scan_dynamic_links();
        // tick_frames drains one bounded batch including visual mirrors.
        self.tick_frames(storage);
        if ferrum_js::Interrupt::requested() {
            return action;
        }
        if self.js_enabled && !self.deferred_tick_work {
            self.spawn_pending_dynamic_scripts();
            self.flush_ordered_scripts_budgeted(script_deadline);
            if ferrum_js::Interrupt::requested() {
                return action;
            }
            self.spawn_pending_dynamic_scripts();
        }

        // 2. Tick JS timers, 60 FPS `requestAnimationFrame`, GC & `localStorage` persistence
        self.flush_pending_passive_wheel(None);
        let mut js_nav: Option<String> = None;
        let mut js_nav_ref_pol: Option<ferrum_net::ReferrerPolicy> = None;
        let mut js_nav_creator_base: Option<Url> = None;
        let mut js_nav_creator_origin: Option<String> = None;
        let mut js_nav_explicit_blank = false;
        let mut form_request = None;
        let mut js_reload = false;
        let mut js_replace = false;
        let mut js_scroll: Option<(f32, f32)> = None;
        let can_defer = self.can_defer_hydration_layout();
        let mut bump_epoch = false;
        let mut dom_mutated_in_tick = false;
        if let Some(js) = &mut self.js {
            js.suppress_idle = recent_scroll || self.pointer.has_pending_retest();
            js.viewport_size = (self.viewport_w / self.zoom, self.viewport_h / self.zoom);
            if js.pending_scroll.is_none() {
                js.scroll_pos = (self.scroll_x / self.zoom, self.scroll_y / self.zoom);
            }
            js.dark_mode = self.dark_mode;
            let _ = js.set_reduced_motion(self.reduced_motion);

            let was_dirty = self.needs_repaint
                || image_anim_changed
                || (self.needs_style_and_layout && !can_defer)
                || self.hover_style_dirty
                || js.dom_mutated
                || js.focus_changed
                || js.pending_scroll.is_some()
                || js.has_pending_child_scroll()
                || !js.view.pending_elements.is_empty();
            let old_fs_len = js.doc.fullscreen.len();
            let before_dirty_gen = js.doc.visual_generation;
            let js_start = std::time::Instant::now();
            // Only throttle heavy handlers during a wheel gesture. Outside
            // gestures, blocking scripts and hydration keep their normal pace.
            let heavy_js = self.last_js_tick_cost >= std::time::Duration::from_millis(4);
            let js_gap = if heavy_js && recent_scroll {
                (self.last_js_tick_cost * 3).clamp(
                    std::time::Duration::from_millis(16),
                    std::time::Duration::from_millis(50),
                )
            } else {
                std::time::Duration::ZERO
            };
            // Never let a steady stream of completed downloads starve the
            // script tasks responsible for fetching the next media segment.
            let media_due = playing_media && self.last_full_js_tick_at.is_none_or(|last| {
                js_start.duration_since(last) >= std::time::Duration::from_millis(48)
            });
            let timer_due = media_due || self.last_js_tick_at.is_none_or(|last| {
                js_start.duration_since(last) >= js_gap
            });
            let tab_has_layout = self.layout.is_some();
            let shared_layout = match (&self.layout, &js.view.layout) {
                (Some(tab_tree), Some(view_tree)) => Rc::ptr_eq(tab_tree, view_tree),
                _ => false,
            };
            if shared_layout {
                // A synchronous reflow must update the retained tree in place
                // instead of deep-cloning it while the tab still aliases it.
                self.layout = None;
            }
            if self.frames.ancestor_microtasks_pending
                || self.frames.has_same_origin_descendant_microtasks(js)
            {
                self.frames.with_children(js, JsRuntime::tick_microtasks_only);
            } else if playing_media && tab_has_layout
                && !media_due && self.deferred_tick_work
            {
                js.tick_media_only();
            } else if timer_due {
                self.last_full_js_tick_at = Some(js_start);
                self.frames.with_children(js, JsRuntime::tick_timers_and_raf);
                self.last_js_tick_at = Some(std::time::Instant::now());
                self.last_js_tick_cost = js_start.elapsed();
            } else {
                self.frames.with_children(js, JsRuntime::tick_scroll_frame);
            }
            if shared_layout && self.layout.is_none() {
                self.layout = js.view.layout.clone();
            }
            let canvas_changed = std::mem::take(&mut js.canvas_dirty);
            let anim_changed = js.animation_changed();
            let dirty_media = js.take_dirty_media_nodes();
            let fs_changed = js.doc.fullscreen.len() != old_fs_len;
            let js_visual_change = js.dom_mutated
                || js.focus_changed
                || fs_changed
                || js.doc.visual_generation != before_dirty_gen
                || js.pending_scroll.is_some()
                || js.has_pending_child_scroll()
                || !js.view.pending_elements.is_empty()
                || canvas_changed;
            let defer_hydration_dom = js.dom_mutated
                && !fs_changed
                && !js.focus_changed
                && playing_media
                && self.layout.is_some()
                && (!self.needs_style_and_layout || self.layout_deferrable)
                && self
                    .last_full_layout_at
                    .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(90));
            let overlay_video_only = !dirty_media.is_empty()
                && self.promoted_video_node.is_some()
                && dirty_media.iter().all(|&n| Some(n) == self.promoted_video_node);
            let all_main_media = dirty_media
                .iter()
                .all(|&n| js.doc.nodes.get(n.0).is_some_and(|node| node.owner_doc == js.doc.root()));
            if !dirty_media.is_empty()
                && all_main_media
                && !was_dirty
                && !canvas_changed
                && !anim_changed
                && (!js.dom_mutated || (defer_hydration_dom && overlay_video_only))
                && !js.focus_changed
                && !fs_changed
                && js.pending_scroll.is_none()
                && !js.has_pending_child_scroll()
                && js.view.pending_elements.is_empty()
            {
                for nid in dirty_media {
                    if !self.video_only_nodes.contains(&nid) {
                        self.video_only_nodes.push(nid);
                    }
                }
                self.needs_repaint = true;
            } else if js_visual_change || anim_changed || !dirty_media.is_empty() {
                self.video_only_nodes.clear();
                if js_visual_change || !dirty_media.is_empty() {
                    bump_epoch = true;
                }
                self.needs_repaint = true;
            }
            for (&fnid, full_url) in &js.loaded_frame_urls {
                self.interaction.visited_hrefs.insert(full_url.clone());
                if let Some(raw_src) = js.doc.get_attribute(fnid, "src") {
                    self.interaction.visited_hrefs.insert(raw_src);
                }
            }
            storage.flush_local_storage();
            if std::mem::take(&mut js.dom_mutated) {
                dom_mutated_in_tick = true;
                if defer_hydration_dom {
                    self.layout_deferrable = true;
                    self.deferred_tick_work = true;
                } else {
                    self.layout_deferrable = false;
                }
                self.needs_style_and_layout = true;
                if !(defer_hydration_dom && overlay_video_only && !was_dirty && !image_anim_changed) {
                    self.video_only_nodes.clear();
                    bump_epoch = true;
                }
                self.needs_repaint = true;
                if let Some(new_t) = js.doc.title()
                    && new_t != self.title
                {
                    self.title = new_t;
                    action = TabAction::TitleOrUrlChanged;
                }
            }
            let main_root = js.doc.root();
            let pending_main: Vec<NodeId> = js
                .view
                .pending_elements
                .iter()
                .copied()
                .filter(|&id| {
                    js.doc
                        .nodes
                        .get(id.0)
                        .is_none_or(|n| n.owner_doc == main_root)
                })
                .collect();
            for id in pending_main {
                js.view.pending_elements.remove(&id);
                let moved_x = view::copy_scroll(&mut self.elem_scroll_x, &js.view.offsets_x, id);
                let moved_y = view::copy_scroll(&mut self.elem_scroll_y, &js.view.offsets, id);
                if moved_x || moved_y {
                    self.pointer.defer_retest(std::time::Duration::from_millis(200));
                    self.video_only_nodes.clear();
                    self.needs_repaint = true;
                    view::notify(js, Some(id));
                }
            }
            js.release_disconnected_pointer_captures();
            js_scroll = js.pending_scroll.take();
            js_nav = js.pending_navigation.take();
            js_nav_ref_pol = js.pending_navigation_referrer_policy.take();
            js_nav_creator_base = js.pending_navigation_creator_base.take();
            js_nav_creator_origin = js.pending_navigation_creator_origin.take();
            js_nav_explicit_blank = std::mem::take(&mut js.pending_navigation_explicit_blank);
            form_request = js.pending_form.take();
            js_replace = std::mem::take(&mut js.replace_navigation);
            if js.pending_reload {
                js.pending_reload = false;
                js_reload = true;
            }
        }
        self.flush_pending_popup_messages();
        self.drain_js_popup_queues(false);
        self.drain_js_transfers();
        self.harvest_js_telemetry();
        let _ = self.sync_focus_from_js();
        if dom_mutated_in_tick {
            self.scan_eager_images();
            self.sync_rendered_image_animations(std::time::Instant::now());
        }
        if ferrum_js::Interrupt::requested() {
            return action;
        }
        self.sync_select_popup();
        self.spawn_pending_dynamic_scripts();
        self.scan_dynamic_links();
        if bump_epoch {
            self.bump_paint_epoch();
        }
        if self.apply_history_changes() {
            action = TabAction::TitleOrUrlChanged;
        }
        let history_delta = self.js.as_mut().and_then(JsRuntime::take_history_delta);
        if let Some((sx, sy)) = js_scroll {
            let old = (self.scroll_x, self.scroll_y);
            self.scroll_x = sx * self.zoom;
            self.scroll_y = sy * self.zoom;
            self.clamp_scroll();
            if old != (self.scroll_x, self.scroll_y) {
                self.smooth_scroll.cancel();
                self.pointer.defer_retest(std::time::Duration::from_millis(200));
                self.video_only_nodes.clear();
                self.needs_repaint = true;
                if let Some(js) = &mut self.js {
                    js.scroll_pos = (self.scroll_x / self.zoom, self.scroll_y / self.zoom);
                    view::notify(js, None);
                }
            }
        }
        let mut post_scroll_dom_mutated = false;
        let mut post_scroll_visual_dirty = false;
        if let Some(js) = &mut self.js
            && js.has_pending_scroll_events()
        {
            let post_vgen = js.doc.visual_generation;
            js.flush_scroll_events();
            let dom_mut = std::mem::take(&mut js.dom_mutated);
            let canvas_mut = std::mem::take(&mut js.canvas_dirty);
            let focus_mut = js.focus_changed;
            let vgen_mut = js.doc.visual_generation != post_vgen;
            if dom_mut || canvas_mut || focus_mut || vgen_mut {
                post_scroll_dom_mutated = dom_mut;
                post_scroll_visual_dirty = true;
            }
        }
        if post_scroll_visual_dirty {
            let _ = self.sync_focus_from_js();
            if post_scroll_dom_mutated {
                self.needs_style_and_layout = true;
                self.layout_deferrable = false;
                self.scan_eager_images();
                self.sync_rendered_image_animations(std::time::Instant::now());
            }
            self.video_only_nodes.clear();
            self.bump_paint_epoch();
            self.needs_repaint = true;
        }

        if let Some(nav_str) = js_nav {
            let trimmed_nav = nav_str.trim();
            let resolved_target = if trimmed_nav.eq_ignore_ascii_case("about:blank") {
                Url::parse("about:blank").ok()
            } else {
                self.resolve_base_url.join(&nav_str).ok()
            };
            if let Some(target) = resolved_target {
                let is_blank =
                    target.scheme == "about" && target.opaque.as_deref() == Some("blank");
                if is_blank || self.url.allows_navigation_to(&target) {
                    let blank_creator = if is_blank
                        && !self.frames.context.as_ref().is_some_and(|c| c.opaque)
                        && self.popup_sandbox.is_none_or(|sb| sb.allow_same_origin)
                    {
                        if js_nav_explicit_blank {
                            let origin = js_nav_creator_origin
                                .filter(|o| !o.is_empty() && o != "null");
                            let base_url = origin.as_ref().and_then(|_| {
                                js_nav_creator_base
                                    .filter(|u| matches!(u.scheme.as_str(), "http" | "https"))
                            });
                            (origin.is_some() || base_url.is_some())
                                .then_some(BlankCreator { base_url, origin })
                        } else {
                            let origin = if matches!(self.url.scheme.as_str(), "http" | "https") {
                                Some(self.url.web_origin())
                            } else if self.url.scheme == "about"
                                && self.url.opaque.as_deref() == Some("blank")
                            {
                                self.creator_origin.clone()
                            } else {
                                None
                            };
                            let base_url = js_nav_creator_base
                                .filter(|u| matches!(u.scheme.as_str(), "http" | "https"))
                                .or_else(|| {
                                    matches!(
                                        self.resolve_base_url.scheme.as_str(),
                                        "http" | "https"
                                    )
                                    .then(|| self.resolve_base_url.clone())
                                })
                                .or_else(|| {
                                    matches!(self.url.scheme.as_str(), "http" | "https")
                                        .then(|| self.url.clone())
                                });
                            (origin.is_some() || base_url.is_some())
                                .then_some(BlankCreator { base_url, origin })
                        }
                    } else {
                        None
                    };
                    let mut req = HttpRequest::get(target);
                    req.initiator_url = Some(self.url.clone());
                    req.referrer_policy = js_nav_ref_pol;
                    self.send_request_with_blank_creator(req, !js_replace, blank_creator, storage);
                    action = TabAction::TitleOrUrlChanged;
                }
            }
        } else if let Some(req) = form_request {
            self.send_request(req, true, storage);
            action = TabAction::TitleOrUrlChanged;
        } else if js_reload {
            self.reload(storage);
        } else if let Some(delta) = history_delta
            && self.step_history(delta, storage)
        {
            action = TabAction::TitleOrUrlChanged;
        }

        // The tick action opens in the background. Keep foreground links
        // in the queue so opened_by_page preserves their focus request.
        if matches!(action, TabAction::None)
            && self
                .pending_open_tabs
                .front()
                .is_some_and(|(gen_id, _, focus)| *gen_id == self.nav_generation && !focus)
            && let Some((_, open_req, _)) = self.pending_open_tabs.pop_front()
        {
            action = TabAction::OpenNewTab(open_req);
        }

        // Timer, rAF, and scroll handlers may rename the browsing context;
        // keep the host field and current history record aligned with the
        // document after JS work in this tick.
        self.capture_window_name_from_js();
        action
    }

    /// Lightweight tick for frames produced while a scroll gesture is active:
    /// keeps CSS/WAAPI animations, budgeted `requestAnimationFrame` callbacks,
    /// `IntersectionObserver`/`ResizeObserver` notifications, and playing media
    /// alive while deferring heavy `setTimeout`/idle hydration work so wheel
    /// input stays responsive without freezing animations or ScrollTrigger scrub.
    pub fn scroll_blit_hits(&self) -> u64 {
        self.scroll_blit_hits
    }

    pub fn paint_epoch(&self) -> u64 {
        self.paint_epoch
    }

    pub fn tick_input(&mut self, storage: &mut BrowserStorage) -> TabAction {
        self.tick_input_frame(storage, false)
    }

    fn tick_input_frame(&mut self, storage: &mut BrowserStorage, presentation_only: bool) -> TabAction {
        if self.worker.is_some() {
            return TabAction::None;
        }
        self.refresh_progress_animation();
        self.deferred_tick_work = presentation_only;
        self.start_painted_media();
        let mut action = TabAction::None;
        let tick_start = std::time::Instant::now();
        let image_anim_changed = self.advance_animated_images();
        let playing_media = self.has_playing_media();
        // Drain completed network/image deliveries with a tight budget so
        // loaded images and subresources are never trapped in `self.rx`
        // during scroll gestures, without ever falling back to an unbounded
        // full `self.tick()` mid-scroll.
        if !presentation_only {
            self.drain_net_rx(
                storage,
                tick_start,
                Some(2),
                Some(tick_start + std::time::Duration::from_millis(2)),
                &mut action,
            );
            // Scripts inserted by a loader can otherwise remain queued for
            // the entire wheel gesture. Start their normal requests, then
            // service at most the first ready script in document order.
            if self.js_enabled && !self.deferred_tick_work
                && !ferrum_js::Interrupt::requested()
                && !ferrum_js::Interrupt::yield_requested()
                && self.js.as_ref().is_some_and(|js| !js.has_pending_microtasks())
            {
                self.spawn_pending_dynamic_scripts();
                if !self.ordered_scripts.is_empty() || !self.defer_scripts.is_empty()
                    || !self.dynamic_ordered_scripts.is_empty()
                {
                    self.flush_ordered_scripts_budgeted(Some(std::time::Instant::now()));
                }
                // Same bounded replay of ready async scripts deferred by a
                // pending checkpoint, so scrolling cannot postpone them.
                // A short slice retains the remainder for the next pass.
                let replay_deadline = std::time::Instant::now()
                    + std::time::Duration::from_millis(4);
                let mut replayed = false;
                while !self.pending_async_scripts.is_empty()
                    && !ferrum_js::Interrupt::requested()
                    && !ferrum_js::Interrupt::yield_requested()
                {
                    if replayed && std::time::Instant::now() >= replay_deadline {
                        self.deferred_tick_work = true;
                        break;
                    }
                    let Some(js) = &mut self.js else { break };
                    if js.has_drainable_microtask_checkpoint() {
                        self.deferred_tick_work = true;
                        break;
                    }
                    // Parser-inserted entries execute only after the scripts
                    // queued ahead of them (see the delivery gate); dynamic
                    // entries skip this gate, so a blocked parser entry must
                    // not hold them back.
                    let blocked_parser_front = self
                        .pending_async_scripts
                        .first()
                        .is_some_and(|entry| entry.parser_inserted)
                        && !self.ordered_scripts.is_empty();
                    let index = if blocked_parser_front {
                        match self
                            .pending_async_scripts
                            .iter()
                            .position(|entry| !entry.parser_inserted)
                        {
                            Some(i) => i,
                            None => break,
                        }
                    } else {
                        0
                    };
                    let entry = self.pending_async_scripts.remove(index);
                    Self::run_external_script(js, entry.nid, entry.ready, false);
                    replayed = true;
                }
            }
        }
        if ferrum_js::Interrupt::requested() {
            return action;
        }
        if self.font_set.take_coalesced_flush(std::time::Instant::now()) {
            self.layout_deferrable = false;
            self.needs_style_and_layout = true;
            self.video_only_nodes.clear();
            self.bump_paint_epoch();
            self.needs_repaint = true;
        }
        self.nearby_images();
        if !presentation_only && let Some(js) = &mut self.js {
            js.flush_image_events();
        }
        self.flush_pending_passive_wheel(Some(2.0));
        if self.is_loading()
            || playing_media
            || self.js.as_ref().is_some_and(|js| {
                js.has_pending_async_work()
                    || js
                        .next_timer_delay()
                        .is_some_and(|d| d <= std::time::Duration::from_millis(60))
            })
        {
            self.deferred_tick_work = true;
        }
        let was_non_video_dirty = self.needs_repaint && self.video_only_nodes.is_empty();
        let mut bump_epoch = false;
        let mut title_changed = false;
        let mut js_scroll = None;
        let mut bump_epoch_media = false;
        let mut dom_mutated_in_scroll = false;
        let mut scroll_dirty_media = Vec::new();
        let mut allow_scroll_overlay_only = false;
        if let Some(js) = &mut self.js {
            js.suppress_idle = true;
            js.viewport_size = (self.viewport_w / self.zoom, self.viewport_h / self.zoom);
            if js.pending_scroll.is_none() {
                js.scroll_pos = (self.scroll_x / self.zoom, self.scroll_y / self.zoom);
            }
            js.dark_mode = self.dark_mode;
            let _ = js.set_reduced_motion(self.reduced_motion);

            let old_fs_len = js.doc.fullscreen.len();
            let before_dirty_gen = js.doc.visual_generation;
            let shared_layout = match (&self.layout, &js.view.layout) {
                (Some(tab_tree), Some(view_tree)) => Rc::ptr_eq(tab_tree, view_tree),
                _ => false,
            };
            if shared_layout {
                self.layout = None;
            }
            if self.frames.ancestor_microtasks_pending
                || self.frames.has_same_origin_descendant_microtasks(js)
            {
                self.frames.with_children(js, JsRuntime::tick_microtasks_only);
            } else if presentation_only {
                self.frames.with_children(js, JsRuntime::tick_scroll_presentation);
            } else {
                self.frames.with_children(js, JsRuntime::tick_scroll_frame);
            }
            if shared_layout && self.layout.is_none() {
                self.layout = js.view.layout.clone();
            }

            let canvas_changed = std::mem::take(&mut js.canvas_dirty);
            let anim_changed = js.animation_changed();
            scroll_dirty_media = js.take_dirty_media_nodes();
            let fs_changed = js.doc.fullscreen.len() != old_fs_len;
            let dom_changed = js.doc.visual_generation != before_dirty_gen;
            allow_scroll_overlay_only = !was_non_video_dirty
                && scroll_dirty_media
                    .iter()
                    .all(|&n| js.doc.nodes.get(n.0).is_some_and(|node| node.owner_doc == js.doc.root()))
                && !image_anim_changed
                && !js.dom_mutated
                && !js.focus_changed
                && !canvas_changed
                && !anim_changed
                && !fs_changed
                && !dom_changed
                && js.pending_scroll.is_none()
                && !js.has_pending_child_scroll()
                && js.view.pending_elements.is_empty()
                && !self.needs_style_and_layout
                && !self.hover_style_dirty;
            if canvas_changed || anim_changed || fs_changed || dom_changed {
                self.video_only_nodes.clear();
                self.needs_repaint = true;
                if canvas_changed || fs_changed || dom_changed {
                    bump_epoch = true;
                }
            }
            storage.flush_local_storage();
            if std::mem::take(&mut js.dom_mutated) {
                dom_mutated_in_scroll = true;
                self.layout_deferrable = false;
                self.needs_style_and_layout = true;
                self.video_only_nodes.clear();
                bump_epoch = true;
                self.needs_repaint = true;
                if let Some(new_t) = js.doc.title()
                    && new_t != self.title
                {
                    self.title = new_t;
                    title_changed = true;
                }
            }
            let main_root = js.doc.root();
            let pending_main: Vec<NodeId> = js
                .view
                .pending_elements
                .iter()
                .copied()
                .filter(|&id| {
                    js.doc
                        .nodes
                        .get(id.0)
                        .is_none_or(|n| n.owner_doc == main_root)
                })
                .collect();
            for id in pending_main {
                js.view.pending_elements.remove(&id);
                let moved_x = view::copy_scroll(&mut self.elem_scroll_x, &js.view.offsets_x, id);
                let moved_y = view::copy_scroll(&mut self.elem_scroll_y, &js.view.offsets, id);
                if moved_x || moved_y {
                    self.pointer.defer_retest(std::time::Duration::from_millis(200));
                    self.video_only_nodes.clear();
                    bump_epoch = true;
                    self.needs_repaint = true;
                    view::notify(js, Some(id));
                }
            }
            js.release_disconnected_pointer_captures();
            js_scroll = js.pending_scroll.take();
        }
        let _ = self.sync_focus_from_js();
        self.sync_select_popup();
        if self.apply_scroll_dirty_media(scroll_dirty_media, allow_scroll_overlay_only) {
            bump_epoch_media = true;
        }
        if dom_mutated_in_scroll {
            self.sync_rendered_image_animations(std::time::Instant::now());
        }
        if let Some((sx, sy)) = js_scroll {
            let old = (self.scroll_x, self.scroll_y);
            self.scroll_x = sx * self.zoom;
            self.scroll_y = sy * self.zoom;
            self.clamp_scroll();
            if old != (self.scroll_x, self.scroll_y) {
                self.smooth_scroll.cancel();
                self.pointer.defer_retest(std::time::Duration::from_millis(200));
                self.video_only_nodes.clear();
                self.needs_repaint = true;
                if let Some(js) = &mut self.js {
                    js.scroll_pos = (self.scroll_x / self.zoom, self.scroll_y / self.zoom);
                    view::notify(js, None);
                }
            }
        }
        let mut post_scroll_dom_mutated = false;
        let mut post_scroll_visual_dirty = false;
        if let Some(js) = &mut self.js
            && js.has_pending_scroll_events()
        {
            let post_vgen = js.doc.visual_generation;
            js.with_scroll_budget(4.0, JsRuntime::flush_scroll_events);
            let dom_mut = std::mem::take(&mut js.dom_mutated);
            let canvas_mut = std::mem::take(&mut js.canvas_dirty);
            let focus_mut = js.focus_changed;
            let vgen_mut = js.doc.visual_generation != post_vgen;
            if dom_mut || canvas_mut || focus_mut || vgen_mut {
                post_scroll_dom_mutated = dom_mut;
                post_scroll_visual_dirty = true;
            }
        }
        if post_scroll_visual_dirty {
            let _ = self.sync_focus_from_js();
            if post_scroll_dom_mutated {
                self.needs_style_and_layout = true;
                self.layout_deferrable = false;
                self.sync_rendered_image_animations(std::time::Instant::now());
            }
            self.video_only_nodes.clear();
            bump_epoch = true;
            self.needs_repaint = true;
        }
        if bump_epoch || bump_epoch_media {
            self.bump_paint_epoch();
        }
        if title_changed {
            action = TabAction::TitleOrUrlChanged;
        }
        self.drain_js_transfers();
        self.harvest_js_telemetry();
        // Input and scroll-frame handlers may also rename the browsing context.
        self.capture_window_name_from_js();
        action
    }

    fn apply_scroll_dirty_media(
        &mut self,
        dirty_media: Vec<NodeId>,
        allow_overlay_only: bool,
    ) -> bool {
        if dirty_media.is_empty() {
            return false;
        }
        let overlay_only = allow_overlay_only
            && self.promoted_video_node.is_some()
            && dirty_media.iter().all(|&n| Some(n) == self.promoted_video_node);
        if overlay_only {
            for nid in dirty_media {
                if !self.video_only_nodes.contains(&nid) {
                    self.video_only_nodes.push(nid);
                }
            }
            self.needs_repaint = true;
            false
        } else if !self.retained_scroll_bufs.is_empty()
            && self.layout.is_some()
            && !self.needs_style_and_layout
            && let Some(js) = &self.js
            && dirty_media.iter().all(|&n| {
                js.doc
                    .nodes
                    .get(n.0)
                    .is_some_and(|node| node.owner_doc == js.doc.root())
            })
            && self
                .retained_scroll_bufs
                .iter()
                .all(|e| e.pending_damage_nodes.len() + dirty_media.len() <= 128)
        {
            // Localize main-document `<video>` frame damage into every retained
            // buffer's `pending_damage_nodes` so retained `scroll_blit` shifts
            // the page and repaints ONLY the video box + newly exposed strip.
            self.video_only_nodes.clear();
            for entry in &mut self.retained_scroll_bufs {
                for &nid in &dirty_media {
                    if !entry.pending_damage_nodes.contains(&nid) {
                        entry.pending_damage_nodes.push(nid);
                    }
                }
            }
            self.needs_repaint = true;
            false
        } else {
            self.video_only_nodes.clear();
            self.needs_repaint = true;
            true
        }
    }

    #[inline]
    pub(super) fn bump_net_ledger(&mut self) {
        self.net_ledger_gen = self.net_ledger_gen.wrapping_add(1);
    }

    fn net_initiator_kind(&self, kind: &NetResourceKind) -> NetInitiatorKind {
        match kind {
            NetResourceKind::MainDocument | NetResourceKind::ViewSourceDocument { .. } => {
                if self.frames.context.is_some() {
                    NetInitiatorKind::Iframe
                } else {
                    NetInitiatorKind::Document
                }
            }
            NetResourceKind::Stylesheet { .. } => NetInitiatorKind::Style,
            NetResourceKind::ExternalScript { .. } => NetInitiatorKind::Script,
            NetResourceKind::Preload { .. } => NetInitiatorKind::Preload,
            NetResourceKind::Image { .. }
            | NetResourceKind::SvgSprite
            | NetResourceKind::Favicon => NetInitiatorKind::Image,
            NetResourceKind::WebFont => NetInitiatorKind::Font,
        }
    }

    fn register_net_log_entry(
        &mut self,
        req_id: u64,
        state: NetReqState,
        kind: NetInitiatorKind,
        method: &str,
        url: &str,
        started_at: std::time::Instant,
    ) {
        self.net_logs.push(NetLogEntry {
            id: req_id,
            state,
            kind,
            method: method.to_owned(),
            url: url.to_owned(),
            status: 0,
            from_cache: false,
            content_type: String::new(),
            size_bytes: 0,
            encoded_body_size: 0,
            transfer_size: 0,
            started_ms: net_clock_ms(started_at),
            duration_ms: 0,
            is_subframe: self.frames.context.is_some(),
        });
        self.cap_completed_net_logs();
        self.bump_net_ledger();
    }

    fn mark_net_log_pending(&mut self, req_id: u64) {
        if let Some(entry) = self.net_logs.iter_mut().rev().find(|e| e.id == req_id)
            && entry.state == NetReqState::Queued
        {
            entry.state = NetReqState::Pending;
            self.bump_net_ledger();
        }
    }

    fn finish_net_log_ok(&mut self, req_id: u64, method: &str, resp: &HttpResponse) {
        let state = if resp.status == 0 && resp.origin_tainted {
            NetReqState::Opaque
        } else {
            NetReqState::Done
        };
        let content_type = resp
            .content_type()
            .unwrap_or("unknown")
            .split(';')
            .next()
            .unwrap_or("unknown")
            .to_owned();
        if let Some(entry) = self.net_logs.iter_mut().rev().find(|e| e.id == req_id) {
            entry.state = state;
            entry.url = resp.final_url.to_string();
            entry.status = resp.status;
            entry.from_cache = resp.from_cache;
            entry.content_type = content_type;
            entry.size_bytes = resp.body.len();
            entry.encoded_body_size = resp.encoded_body_size;
            entry.transfer_size = resp.transfer_size();
            entry.duration_ms = resp.duration_ms;
        } else {
            self.net_logs.push(NetLogEntry {
                id: req_id,
                state,
                kind: NetInitiatorKind::Other,
                method: method.to_owned(),
                url: resp.final_url.to_string(),
                status: resp.status,
                from_cache: resp.from_cache,
                content_type,
                size_bytes: resp.body.len(),
                encoded_body_size: resp.encoded_body_size,
                transfer_size: resp.transfer_size(),
                started_ms: net_now_ms().saturating_sub(resp.duration_ms),
                duration_ms: resp.duration_ms,
                is_subframe: self.frames.context.is_some(),
            });
            self.cap_completed_net_logs();
        }
        self.bump_net_ledger();
    }

    fn finish_net_log_err(
        &mut self,
        req_id: u64,
        started_at: std::time::Instant,
        method: &str,
        url: &str,
        err: &str,
        warn_console: bool,
    ) {
        let canceled = err == "Navigation cancelled" || err == "Request cancelled";
        let state = if canceled {
            NetReqState::Canceled
        } else {
            NetReqState::Failed
        };
        let duration_ms = started_at.elapsed().as_millis() as u64;
        if let Some(entry) = self.net_logs.iter_mut().rev().find(|e| e.id == req_id) {
            entry.state = state;
            entry.status = 0;
            entry.from_cache = false;
            entry.content_type = err.to_owned();
            entry.duration_ms = duration_ms;
        } else if !canceled {
            self.net_logs.push(NetLogEntry {
                id: req_id,
                state,
                kind: NetInitiatorKind::Other,
                method: method.to_owned(),
                url: url.to_owned(),
                status: 0,
                from_cache: false,
                content_type: err.to_owned(),
                size_bytes: 0,
                encoded_body_size: 0,
                transfer_size: 0,
                started_ms: net_clock_ms(started_at),
                duration_ms,
                is_subframe: self.frames.context.is_some(),
            });
            self.cap_completed_net_logs();
        }
        self.bump_net_ledger();
        if warn_console
            && !canceled
            && let Some(js) = &mut self.js
            && js.console.len() < 512
        {
            js.console.push(ConsoleEntry {
                level: LogLevel::Warn,
                text: format!("Network warning ({url}): {err}"),
            });
        }
    }

    fn cancel_active_net_logs(&mut self) {
        let now_ms = net_now_ms();
        let mut changed = false;
        for entry in &mut self.net_logs {
            if entry.state.is_active() {
                entry.state = NetReqState::Canceled;
                entry.duration_ms = now_ms.saturating_sub(entry.started_ms);
                changed = true;
            }
        }
        if changed {
            self.bump_net_ledger();
        }
    }

    fn preserve_outgoing_runtime_net_logs(&mut self, depth: usize) {
        if depth > 4 {
            return;
        }
        self.drain_js_transfers();
        let is_subframe = self.frames.context.is_some();
        let active_js: Vec<NetLogEntry> = self
            .js
            .as_ref()
            .map(|js| {
                js.collect_active_transfers()
                    .into_iter()
                    .map(|t| {
                        let mut entry = NetLogEntry::from_js_transfer(t, is_subframe);
                        entry.state = NetReqState::Canceled;
                        entry
                    })
                    .collect()
            })
            .unwrap_or_default();
        for entry in active_js {
            if entry.id != 0
                && let Some(existing) = self.net_logs.iter_mut().find(|e| e.id == entry.id)
            {
                *existing = entry;
            } else {
                self.net_logs.push(entry);
            }
        }
        let mut child_preserved = Vec::new();
        for child in self.frames.child_tabs_mut() {
            child.preserve_outgoing_runtime_net_logs(depth + 1);
            child.cancel_active_net_logs();
            for mut entry in child.net_logs.drain(..) {
                entry.is_subframe = true;
                child_preserved.push(entry);
            }
        }
        for entry in child_preserved {
            if entry.id != 0
                && let Some(existing) = self.net_logs.iter_mut().find(|e| e.id == entry.id)
            {
                *existing = entry;
            } else {
                self.net_logs.push(entry);
            }
        }
    }

    pub(super) fn absorb_removed_child_net_logs(&mut self, child: &mut Tab) {
        if !self.preserve_net_log {
            return;
        }
        child.preserve_outgoing_runtime_net_logs(0);
        child.cancel_active_net_logs();
        let mut changed = false;
        for mut entry in child.net_logs.drain(..) {
            entry.is_subframe = true;
            if entry.id != 0
                && let Some(existing) = self.net_logs.iter_mut().find(|e| e.id == entry.id)
            {
                *existing = entry;
            } else {
                self.net_logs.push(entry);
            }
            changed = true;
        }
        if changed {
            self.cap_completed_net_logs();
            self.bump_net_ledger();
        }
    }

    fn reset_or_preserve_net_logs_on_nav(&mut self) {
        if self.preserve_net_log {
            self.cancel_active_net_logs();
            self.cap_completed_net_logs();
        } else if !self.net_logs.is_empty() {
            self.net_logs.clear();
            self.bump_net_ledger();
        }
    }

    fn cap_completed_net_logs(&mut self) {
        const MAX_LEDGER_LEN: usize = 512;
        if self.net_logs.len() <= MAX_LEDGER_LEN {
            return;
        }
        let mut to_drop = self.net_logs.len() - MAX_LEDGER_LEN;
        self.net_logs.retain(|e| {
            if to_drop > 0 && !e.state.is_active() {
                to_drop -= 1;
                false
            } else {
                true
            }
        });
    }

    pub(super) fn drain_js_transfers(&mut self) {
        let is_subframe = self.frames.context.is_some();
        let drained = if let Some(js) = &mut self.js {
            if js.transfers.is_empty() {
                false
            } else {
                self.net_logs.extend(
                    js.transfers
                        .drain(..)
                        .map(|r| NetLogEntry::from_js_transfer(r, is_subframe)),
                );
                true
            }
        } else {
            false
        };
        if drained {
            self.cap_completed_net_logs();
            self.bump_net_ledger();
        }
    }

    pub(super) fn harvest_js_telemetry(&mut self) {
        self.harvest_js_telemetry_tree(0);
    }

    fn harvest_js_telemetry_tree(&mut self, depth: usize) {
        if depth > 4 {
            return;
        }
        if !self.frames.is_visual_mirror
            && let Some(js) = &mut self.js
        {
            let tick = js.take_js_tick_telemetry();
            let tick_total = tick.total_us();
            if tick_total > 0 || tick.forced_style_us > 0 || tick.forced_layout_us > 0 {
                if tick_total > 0 {
                    self.telemetry.js_eval_us = tick.eval_us;
                    self.telemetry.js_timers_us = tick.timers_us;
                    self.telemetry.js_raf_us = tick.raf_us;
                    self.telemetry.js_events_us = tick.events_us;
                    self.telemetry.js_microtasks_obs_us = tick.microtasks_obs_us;
                    self.telemetry.js_gc_us = tick.gc_us;
                    self.telemetry.cum_js_us =
                        self.telemetry.cum_js_us.wrapping_add(u64::from(tick_total));
                }
                if tick.forced_style_us > 0 {
                    self.telemetry.style_us = tick.forced_style_us;
                    self.telemetry.cum_style_us = self
                        .telemetry
                        .cum_style_us
                        .wrapping_add(u64::from(tick.forced_style_us));
                }
                if tick.forced_layout_us > 0 {
                    self.telemetry.layout_us = tick.forced_layout_us;
                    self.telemetry.cum_layout_us = self
                        .telemetry
                        .cum_layout_us
                        .wrapping_add(u64::from(tick.forced_layout_us));
                }
                self.telemetry_seq = self.telemetry_seq.wrapping_add(1);
            }
        }
        for child in self.frames.child_tabs_mut() {
            child.harvest_js_telemetry_tree(depth + 1);
        }
    }

    fn tab_time_origin(&self) -> std::time::Instant {
        self.js.as_ref().map_or(self.navigation_started, |js| {
            js.clock_origin().min(self.navigation_started)
        })
    }

    fn collect_timed_long_tasks_tree(
        tab: &Tab,
        origin: std::time::Instant,
        depth: usize,
        out: &mut Vec<(std::time::Instant, PerfLongTask)>,
    ) {
        if depth > 4 {
            return;
        }
        for (ts, item) in &tab.retained_child_long_tasks {
            let mut norm = item.clone();
            norm.at_ms = ts.saturating_duration_since(origin).as_millis() as u64;
            out.push((*ts, norm));
        }
        if let Some(js) = &tab.js {
            let mirror = tab.frames.is_visual_mirror;
            for r in js.long_tasks() {
                let stage = r.stage as u8;
                // Same-runtime visual mirrors do not run JS; only include external
                // Style/Layout/Paint (>= 7) records from mirror carrier runtimes.
                if mirror && stage < 7 {
                    continue;
                }
                out.push((
                    r.recorded_at,
                    PerfLongTask {
                        at_ms: r.recorded_at.saturating_duration_since(origin).as_millis() as u64,
                        duration_us: r.duration_us,
                        stage,
                        is_long_task: r.is_long_task,
                        detail: r.detail.chars().take(120).collect(),
                    },
                ));
            }
        }
        for child in tab.frames.child_tabs() {
            Self::collect_timed_long_tasks_tree(child, origin, depth + 1, out);
        }
    }

    fn trim_timed_long_tasks(tasks: &mut Vec<(std::time::Instant, PerfLongTask)>) {
        tasks.sort_by_key(|(ts, _)| *ts);
        if tasks.len() > 24 {
            let drop_n = tasks.len() - 24;
            tasks.drain(..drop_n);
        }
    }

    pub(super) fn tree_stage_timings(&self) -> (u64, u64, u64, u64, bool, u8, u32) {
        fn walk(tab: &Tab, depth: usize, acc: &mut (u64, u64, u64, u64, u32)) {
            if depth > 4 {
                return;
            }
            if !tab.frames.is_visual_mirror {
                acc.0 = acc.0.wrapping_add(tab.telemetry.cum_js_us);
            }
            acc.1 = acc.1.wrapping_add(tab.telemetry.cum_style_us);
            acc.2 = acc.2.wrapping_add(tab.telemetry.cum_layout_us);
            acc.3 = acc.3.wrapping_add(tab.telemetry.cum_paint_us);
            acc.4 = acc.4.wrapping_add(tab.telemetry_seq);
            for child in tab.frames.child_tabs() {
                walk(child, depth + 1, acc);
            }
        }
        let mut acc = (0u64, 0u64, 0u64, 0u64, 0u32);
        walk(self, 0, &mut acc);
        (
            acc.0,
            acc.1,
            acc.2,
            acc.3,
            self.telemetry.scroll_blit_hit,
            self.telemetry.dirty_pixels_pct,
            acc.4,
        )
    }

    pub(super) fn retire_child_telemetry(&mut self, child: &mut Tab, keep_long_tasks: bool) {
        child.harvest_js_telemetry_tree(0);
        let (c_js, c_style, c_layout, c_paint, _, _, c_seq) = child.tree_stage_timings();
        let any = c_js != 0 || c_style != 0 || c_layout != 0 || c_paint != 0 || c_seq != 0;
        self.telemetry.cum_js_us = self.telemetry.cum_js_us.wrapping_add(c_js);
        self.telemetry.cum_style_us = self.telemetry.cum_style_us.wrapping_add(c_style);
        self.telemetry.cum_layout_us = self.telemetry.cum_layout_us.wrapping_add(c_layout);
        self.telemetry.cum_paint_us = self.telemetry.cum_paint_us.wrapping_add(c_paint);
        if any {
            self.telemetry_seq = self.telemetry_seq.wrapping_add(c_seq.max(1));
        }
        fn zero_tree(tab: &mut Tab, depth: usize) {
            if depth > 4 {
                return;
            }
            tab.telemetry.cum_js_us = 0;
            tab.telemetry.cum_style_us = 0;
            tab.telemetry.cum_layout_us = 0;
            tab.telemetry.cum_paint_us = 0;
            tab.telemetry_seq = 0;
            for sub in tab.frames.child_tabs_mut() {
                zero_tree(sub, depth + 1);
            }
        }
        zero_tree(child, 0);
        if keep_long_tasks {
            let origin = self.tab_time_origin();
            Self::collect_timed_long_tasks_tree(
                child,
                origin,
                0,
                &mut self.retained_child_long_tasks,
            );
            Self::trim_timed_long_tasks(&mut self.retained_child_long_tasks);
        }
    }

    fn retire_all_children_telemetry(&mut self) {
        let mut total = (0u64, 0u64, 0u64, 0u64, 0u32);
        for child in self.frames.child_tabs_mut() {
            child.harvest_js_telemetry_tree(0);
            let (c_js, c_style, c_layout, c_paint, _, _, c_seq) = child.tree_stage_timings();
            total.0 = total.0.wrapping_add(c_js);
            total.1 = total.1.wrapping_add(c_style);
            total.2 = total.2.wrapping_add(c_layout);
            total.3 = total.3.wrapping_add(c_paint);
            total.4 = total.4.wrapping_add(c_seq);
        }
        if total != (0, 0, 0, 0, 0) {
            self.telemetry.cum_js_us = self.telemetry.cum_js_us.wrapping_add(total.0);
            self.telemetry.cum_style_us = self.telemetry.cum_style_us.wrapping_add(total.1);
            self.telemetry.cum_layout_us = self.telemetry.cum_layout_us.wrapping_add(total.2);
            self.telemetry.cum_paint_us = self.telemetry.cum_paint_us.wrapping_add(total.3);
            self.telemetry_seq = self.telemetry_seq.wrapping_add(total.4.max(1));
        }
    }

    fn local_active_network_counts(&self, depth: usize) -> (usize, usize) {
        if depth > 4 {
            return (0, 0);
        }
        let mut doc_net = self.pending_requests + self.pending_preload_requests;
        let mut bg_net = self
            .js
            .as_ref()
            .map_or(0, JsRuntime::active_transfer_count);
        for child in self.frames.child_tabs() {
            let (cd, cb) = child.local_active_network_counts(depth + 1);
            doc_net = doc_net.saturating_add(cd);
            bg_net = bg_net.saturating_add(cb);
        }
        (doc_net, bg_net)
    }

    /// Returns `(pending_doc_net, pending_bg_net)` for this tab (and child frames / Workers).
    pub fn active_network_counts(&self) -> (u16, u16) {
        if let Some(worker) = &self.worker {
            return worker.active_network_counts(self.pending_requests > 0);
        }
        let (d, b) = self.local_active_network_counts(0);
        (d.min(u16::MAX as usize) as u16, b.min(u16::MAX as usize) as u16)
    }

    #[inline]
    pub fn pending_total_net(&self) -> u16 {
        let (d, b) = self.active_network_counts();
        d.saturating_add(b)
    }

    pub(super) fn combined_net_activity_gen(&self) -> u64 {
        fn walk(tab: &Tab, depth: usize) -> u64 {
            if depth > 4 {
                return 0;
            }
            let mut g = tab.net_ledger_gen;
            if let Some(js) = &tab.js {
                g = g.wrapping_add(js.net_activity_gen());
            }
            for child in tab.frames.child_tabs() {
                g = g.wrapping_add(walk(child, depth + 1));
            }
            g
        }
        walk(self, 0)
    }

    pub(super) fn collect_perf_snapshot(&self) -> PerfSnapshot {
        #[derive(Default)]
        struct TreePerfAcc {
            js_eval_us: u32,
            js_timers_us: u32,
            js_raf_us: u32,
            js_events_us: u32,
            js_microtasks_obs_us: u32,
            js_gc_us: u32,
            style_us: u32,
            layout_us: u32,
            paint_us: u32,
            style_recalcs: u32,
            layout_passes: u32,
            paint_passes: u32,
            dom_nodes: u32,
            styled_nodes: u32,
            layout_boxes: u32,
            decoded_images: u32,
            child_tabs: usize,
            in_heap_children: usize,
            active_workers: usize,
            js_live_objects: u32,
            js_heap_bytes: u64,
            image_bytes: u64,
            retained_media: u64,
        }

        fn walk(tab: &Tab, depth: usize, acc: &mut TreePerfAcc) {
            if depth > 4 {
                return;
            }
            let mirror = tab.frames.is_visual_mirror;
            acc.style_us = acc.style_us.saturating_add(tab.telemetry.style_us);
            acc.layout_us = acc.layout_us.saturating_add(tab.telemetry.layout_us);
            acc.paint_us = acc.paint_us.saturating_add(tab.telemetry.paint_us);
            acc.style_recalcs = acc
                .style_recalcs
                .saturating_add(tab.telemetry.style_recalcs);
            acc.layout_passes = acc
                .layout_passes
                .saturating_add(tab.telemetry.layout_passes);
            acc.paint_passes = acc.paint_passes.saturating_add(tab.telemetry.paint_passes);
            acc.styled_nodes = acc.styled_nodes.saturating_add(tab.styles.len() as u32);
            acc.layout_boxes = acc.layout_boxes.saturating_add(
                tab.layout
                    .as_ref()
                    .map_or(0, |l| l.node_bounds.len() as u32),
            );
            acc.decoded_images = acc.decoded_images.saturating_add(tab.images.len() as u32);
            acc.image_bytes = acc.image_bytes.saturating_add(tab.image_queue.bytes as u64);
            for svg in tab.svg_cache.values() {
                acc.image_bytes = acc.image_bytes.saturating_add(svg.data.len() as u64);
            }
            if !mirror {
                if depth > 0 {
                    acc.child_tabs += 1;
                }
                acc.dom_nodes = acc
                    .dom_nodes
                    .saturating_add(tab.doc().map_or(0, |d| d.nodes.len() as u32));
                acc.js_eval_us = acc.js_eval_us.saturating_add(tab.telemetry.js_eval_us);
                acc.js_timers_us = acc
                    .js_timers_us
                    .saturating_add(tab.telemetry.js_timers_us);
                acc.js_raf_us = acc.js_raf_us.saturating_add(tab.telemetry.js_raf_us);
                acc.js_events_us = acc
                    .js_events_us
                    .saturating_add(tab.telemetry.js_events_us);
                acc.js_microtasks_obs_us = acc
                    .js_microtasks_obs_us
                    .saturating_add(tab.telemetry.js_microtasks_obs_us);
                acc.js_gc_us = acc.js_gc_us.saturating_add(tab.telemetry.js_gc_us);
                if let Some(js) = &tab.js {
                    let (objs, heap_b) = js.approx_heap_stats();
                    acc.js_live_objects = acc.js_live_objects.saturating_add(objs);
                    acc.js_heap_bytes = acc.js_heap_bytes.saturating_add(heap_b);
                    acc.retained_media = acc
                        .retained_media
                        .saturating_add(js.retained_media_bytes());
                    acc.active_workers = acc
                        .active_workers
                        .saturating_add(js.active_worker_count());
                    acc.in_heap_children = acc
                        .in_heap_children
                        .saturating_add(js.active_child_realm_count());
                }
            }
            for child in tab.frames.child_tabs() {
                walk(child, depth + 1, acc);
            }
        }

        let mut acc = TreePerfAcc::default();
        walk(self, 0, &mut acc);
        let origin = self.tab_time_origin();
        let mut timed_tasks = Vec::new();
        Self::collect_timed_long_tasks_tree(self, origin, 0, &mut timed_tasks);
        Self::trim_timed_long_tasks(&mut timed_tasks);
        let long_tasks: Vec<PerfLongTask> = timed_tasks.into_iter().map(|(_, t)| t).collect();

        PerfSnapshot {
            js_eval_us: acc.js_eval_us,
            js_timers_us: acc.js_timers_us,
            js_raf_us: acc.js_raf_us,
            js_events_us: acc.js_events_us,
            js_microtasks_obs_us: acc.js_microtasks_obs_us,
            js_gc_us: acc.js_gc_us,
            style_us: acc.style_us,
            layout_us: acc.layout_us,
            paint_us: acc.paint_us,
            scroll_blit_hit: self.telemetry.scroll_blit_hit,
            scroll_blit_hit_pct: self.telemetry.scroll_blit_hit_pct(),
            dirty_pixels_pct: self.telemetry.dirty_pixels_pct,
            gpu_nv12_active: self.promoted_video_node.is_some(),
            style_recalcs: acc.style_recalcs,
            layout_passes: acc.layout_passes,
            paint_passes: acc.paint_passes,
            dom_nodes: acc.dom_nodes,
            styled_nodes: acc.styled_nodes,
            layout_boxes: acc.layout_boxes,
            decoded_images: acc.decoded_images,
            active_subframes: (acc.child_tabs + acc.in_heap_children).min(u16::MAX as usize) as u16,
            active_workers: acc.active_workers.min(u16::MAX as usize) as u16,
            js_live_objects: acc.js_live_objects,
            js_heap_bytes: acc.js_heap_bytes,
            image_media_bytes: acc.image_bytes.saturating_add(acc.retained_media),
            long_tasks,
        }
    }

    /// Polls `(working_set_bytes, private_commit_bytes)` at most every 500 ms (2 Hz).
    pub fn process_memory_bytes(&mut self) -> (u64, u64) {
        if let Some(worker) = &mut self.worker {
            return worker.poll_process_memory();
        }
        let now = std::time::Instant::now();
        if self
            .last_ram_poll
            .is_none_or(|t| now.saturating_duration_since(t) >= std::time::Duration::from_millis(500))
        {
            self.last_ram_poll = Some(now);
            if let Some(mem) = ferrum_platform::current_process_memory_bytes() {
                self.cached_ram_bytes = mem;
            }
        }
        self.cached_ram_bytes
    }

    /// Non-mutating read of the latest 2 Hz sampled `(working_set_bytes, private_commit_bytes)`.
    pub fn cached_memory_bytes(&self) -> (u64, u64) {
        if let Some(worker) = &self.worker {
            return worker.cached_process_memory();
        }
        self.cached_ram_bytes
    }

    /// Elapsed milliseconds for an unacknowledged renderer work turn (`0` when responsive).
    pub fn live_stall_ms(&self, now: std::time::Instant) -> u32 {
        self.worker
            .as_ref()
            .map_or(0, |w| w.live_stall_ms(now))
    }

    /// Milliseconds elapsed on the UI thread since the latest remote `Inspector`
    /// network snapshot arrived (`0` for synchronous in-process tabs).
    pub fn net_snapshot_elapsed_ms(&self, now: std::time::Instant) -> u64 {
        self.worker
            .as_ref()
            .map_or(0, |w| w.net_snapshot_elapsed_ms(now))
    }

    /// Returns `(cum_js_us, cum_style_us, cum_layout_us, cum_paint_us, scroll_blit_hit, dirty_pixels_pct, telemetry_seq, renderer_epoch)`
    /// for monotonic per-frame stage delta computation in `AppPerfState`.
    pub fn latest_stage_timings(&self) -> (u64, u64, u64, u64, bool, u8, u32, u32) {
        if let Some(worker) = &self.worker {
            return worker.latest_stage_timings();
        }
        let (js, style, layout, paint, blit, dirty, seq) = self.tree_stage_timings();
        (js, style, layout, paint, blit, dirty, seq, 0)
    }

    pub fn set_viewport(&mut self, w: f32, h: f32, dark_mode: bool) {
        if let Some(worker) = &self.worker {worker.viewport(w,h,dark_mode);}
        let min = if self.frames.context.is_some() { 1.0 } else { 120.0 };
        let nw = w.max(min);
        let nh = h.max(min);
        if (self.viewport_w - nw).abs() > 0.5
            || (self.viewport_h - nh).abs() > 0.5
            || self.dark_mode != dark_mode
        {
            let resized=(self.viewport_w - nw).abs() > 0.5
                || (self.viewport_h - nh).abs() > 0.5;
            if resized {
                self.smooth_scroll.cancel();
            }
            self.viewport_w = nw;
            self.viewport_h = nh;
            let dark_changed = self.dark_mode != dark_mode;
            self.dark_mode = dark_mode;
            self.layout_deferrable = false;
            self.needs_style_and_layout = true;
            self.reset_scan_caches();
            self.bump_paint_epoch();
            self.needs_repaint = true;
            if dark_changed {
                self.propagate_dark_mode(dark_mode);
            }

            if let Some(js) = &mut self.js {
                js.resize_viewport((nw / self.zoom,nh / self.zoom),dark_mode);
                if !resized {return;}
                let _ = dispatch_dom_event(
                    js,
                    None,
                    DomEventInit {
                        event_type: String::from("resize"),
                        bubbles: false,
                        ..Default::default()
                    },
                );
            }
        }
    }

    pub fn set_zoom(&mut self, new_zoom: f32) {
        if let Some(w) = &self.worker {w.post(Command::Zoom(new_zoom));}
        let z = (new_zoom * 20.0).round() / 20.0;
        let z = z.clamp(0.5, 3.0);
        if (self.zoom - z).abs() > 0.01 {
            self.smooth_scroll.cancel();
            self.zoom = z;
            if let Some(js) = &mut self.js {
                js.resize_viewport((self.viewport_w/z,self.viewport_h/z),self.dark_mode);
                dispatch_dom_event(js,None,DomEventInit{event_type:"resize".into(),..Default::default()});
            }
            self.layout_deferrable = false;
            self.needs_style_and_layout = true;
            self.reset_scan_caches();
            self.bump_paint_epoch();
            self.needs_repaint = true;
        }
    }

    fn refresh_animated_layers(&mut self) -> bool {
        let (Some(js), Some(tree)) = (&mut self.js, &mut self.layout) else { return false; };
        if js.view.take_forked() && !js.dom_mutated {
            // The script runtime applied animated layers to a copy-on-write fork of
            // the snapshot (synchronous geometry reads / observers). Adopt it.
            if let Some(forked) = js.view.layout.as_ref() {
                *tree = Rc::clone(forked);
                self.styles = Rc::clone(&js.view.styles);
            }
        }
        if js.dom_mutated || js.view.layout.as_ref().is_none_or(|previous| !Rc::ptr_eq(previous, tree))
            || !Rc::ptr_eq(&js.view.styles, &self.styles)
            || Rc::strong_count(tree) != 2 || Rc::strong_count(&self.styles) != 2
        {
            return false;
        }
        let Some((layers, paint_only)) = js.animation_sample() else { return false; };
        if layers.is_empty() {
            js.acknowledge_animation();
            return true;
        }
        if !paint_only
            && (js.view.cascade.has_sizes() || js.view.cascade.has_container_type())
        {
            // Container-query sizes must be re-measured after a geometry
            // animation; let the host's full ensure_layout path run the
            // incremental cascade/layout loop instead of a full rebuild here.
            return false;
        }
        // Detect animated inline `<svg>` roots (or animated descendants inside
        // `<svg>`) so `svg_cache` never serves stale rasters across animation
        // ticks without `ensure_layout`.
        let svg_root_of = |doc: &Document, nid: NodeId| -> Option<NodeId> {
            let mut cur = Some(nid);
            let mut found = None;
            while let Some(c) = cur {
                if doc.as_element(c).is_some_and(|el| el.tag_name == "svg") {
                    found = Some(c);
                }
                cur = doc.nodes.get(c.0).and_then(|n| n.parent);
            }
            found
        };
        let mut animated_svg_roots: Vec<NodeId> = Vec::new();
        let mut has_svg_id_target = false;
        for &nid in layers.keys() {
            if let Some(root) = svg_root_of(&js.doc, nid) {
                if !animated_svg_roots.contains(&root) {
                    animated_svg_roots.push(root);
                }
                let mut cur = Some(nid);
                while let Some(c) = cur {
                    if js.doc.as_element(c).is_some_and(|el| {
                        el.namespace == ferrum_html::Namespace::Svg
                            && el.get_attr("id").is_some_and(|v| !v.is_empty())
                    }) {
                        has_svg_id_target = true;
                        break;
                    }
                    if c == root {
                        break;
                    }
                    cur = js.doc.nodes.get(c.0).and_then(|n| n.parent);
                }
            }
        }
        // Check whether a paint-only animation update (including leaf/clipped
        // `transform`/`opacity`/`clip-path` animations and clipped `::before`/`::after`
        // shimmers) can stay on localized damage rects without wiping `retained_scroll_bufs`.
        let mut localized_anim_nodes: Option<Vec<NodeId>> = None;
        let mut captured_old_rects: Vec<Vec<Rect>> = Vec::new();
        let mut candidate_damage_nodes: Vec<NodeId> = Vec::new();
        if paint_only
            && !has_svg_id_target
            && !self.retained_scroll_bufs.is_empty()
            && layers.iter().all(|(&nid, new_st)| {
                let Some(old_st) = self.styles.get(&nid) else {
                    return false;
                };
                if js.doc.as_element(nid).is_some_and(|el| {
                    matches!(el.tag_name.as_str(), "html" | "body")
                }) {
                    // `<html>`/`<body>` backgrounds can propagate across the entire
                    // viewport canvas beyond the element's own border box.
                    return false;
                }
                if let Some(svg_root) = svg_root_of(&js.doc, nid)
                    && svg_root != nid
                {
                    // Inline `<svg>` always rasterizes clipped to its own `(cw, ch)` box
                    // in `paint_and_hit.rs`, so animating an SVG descendant stays strictly
                    // inside `svg_root`'s rect unless the `<svg>` has filters/box-shadows.
                    let Some(root_st) = self.styles.get(&svg_root) else {
                        return false;
                    };
                    if root_st.filters.is_some() || !root_st.box_shadows.is_empty() {
                        return false;
                    }
                    if !candidate_damage_nodes.contains(&svg_root) {
                        candidate_damage_nodes.push(svg_root);
                    }
                    return true;
                }
                if old_st.filters.is_some()
                    || new_st.filters.is_some()
                {
                    return false;
                }
                let pseudo_ok =
                    |old_p: Option<&ComputedStyle>, new_p: Option<&ComputedStyle>| -> bool {
                        if old_p == new_p {
                            return true;
                        }
                        let (Some(op), Some(np)) = (old_p, new_p) else {
                            return false;
                        };
                        if op.filters.is_some()
                            || np.filters.is_some()
                            || !op.box_shadows.is_empty()
                            || !np.box_shadows.is_empty()
                            || op.position == ferrum_css::Position::Fixed
                            || np.position == ferrum_css::Position::Fixed
                        {
                            return false;
                        }
                        if !old_st.overflow_hidden
                            || !new_st.overflow_hidden
                            || old_st.overflow_x == ferrum_css::style::Overflow::Visible
                            || old_st.overflow_y == ferrum_css::style::Overflow::Visible
                            || !tree.node_clips_pseudo_children(nid)
                        {
                            return false;
                        }
                        if (op.position == ferrum_css::Position::Absolute
                            || np.position == ferrum_css::Position::Absolute)
                            && old_st.position == ferrum_css::Position::Static
                            && !old_st.establishes_containing_block()
                        {
                            return false;
                        }
                        true
                    };
                if !pseudo_ok(old_st.before_block.as_deref(), new_st.before_block.as_deref())
                    || !pseudo_ok(old_st.after_block.as_deref(), new_st.after_block.as_deref())
                {
                    return false;
                }
                let affects_descendants = old_st.transforms.active()
                    || new_st.transforms.active()
                    || old_st.opacity != new_st.opacity
                    || old_st.visibility_hidden != new_st.visibility_hidden
                    || old_st.clip_path != new_st.clip_path
                    || old_st.clip_inset != new_st.clip_inset
                    || old_st.has_clip_path != new_st.has_clip_path;
                if affects_descendants && !tree.node_is_leaf_or_clipped(nid) {
                    return false;
                }
                if !candidate_damage_nodes.contains(&nid) {
                    candidate_damage_nodes.push(nid);
                }
                true
            })
            && self
                .retained_scroll_bufs
                .iter()
                .all(|e| e.pending_damage_nodes.len() + candidate_damage_nodes.len() <= 128)
        {
            let cur_elem = elem_scroll_snapshot(&self.elem_scroll_x, &self.elem_scroll_y);
            let offsets = ScrollAxes {
                x: &self.elem_scroll_x,
                y: &self.elem_scroll_y,
            };
            let mut all_ok = true;
            captured_old_rects.reserve(self.retained_scroll_bufs.len());
            for entry in &self.retained_scroll_bufs {
                if entry.elem_scroll != cur_elem {
                    all_ok = false;
                    break;
                }
                let entry_scale = f32::from_bits(entry.zoom_bits).max(0.1);
                let sx = f32::from_bits(entry.scroll_x_bits) / entry_scale;
                let sy = entry.scroll_y / entry_scale;
                let mut rects = Vec::new();
                for &nid in &candidate_damage_nodes {
                    let outset = self
                        .styles
                        .get(&nid)
                        .map_or([6.0; 4], style_ink_outset);
                    match tree.node_viewport_rect_with_outset(nid, sx, sy, Some(&offsets), outset) {
                        Some(r) if r.width > 0.0 && r.height > 0.0 => {
                            rects.push(r);
                        }
                        Some(_) => {}
                        None => {
                            all_ok = false;
                            break;
                        }
                    }
                }
                if !all_ok {
                    break;
                }
                captured_old_rects.push(rects);
            }
            if all_ok {
                localized_anim_nodes = Some(candidate_damage_nodes);
            } else {
                captured_old_rects.clear();
            }
        }
        // Release the script snapshot while updating the same allocations.
        js.view.layout = None;
        js.view.styles = Rc::default();
        let bounds_changed = if paint_only {
            Rc::make_mut(tree).update_layers(&layers)
        } else {
            true
        };
        if !paint_only {
            // Geometry animation: reuse the previous box tree through the
            // incremental updater when possible instead of rebuilding every
            // frame. Pages with measured @container sizes keep the old path so
            // a resized container can invalidate the cascade cleanly.
            let mut next_styles = (*self.styles).clone();
            next_styles.extend(layers);
            if js.animations_affect_font_metrics() {
                ferrum_layout::resolve_line_heights(&mut next_styles, &mut js.fonts);
            }
            let css_vp = MediaViewport {
                width: (self.viewport_w / self.zoom).max(120.0),
                height: (self.viewport_h / self.zoom).max(120.0),
                dark_mode: self.dark_mode,
                reduced_motion: js.reduced_motion,
            };
            let sheets: Vec<Rc<Stylesheet>> = self
                .stylesheets
                .iter()
                .map(|(_, sheet)| Rc::clone(sheet))
                .collect();
            let next_styles_rc = Rc::new(next_styles);
            let fp = layout_fingerprint(
                js,
                &next_styles_rc,
                &self.images,
                &self.interaction,
                &sheets,
                css_vp,
            );
            let mut updated = false;
            if !js.view.cascade.has_sizes()
                && let Ok(plan) = ferrum_layout::plan_update(
                    &**tree,
                    &LayoutContext {
                        doc: &js.doc,
                        styles: &next_styles_rc,
                        fonts: &mut js.fonts,
                        images: &self.images,
                        viewport_w: css_vp.width,
                        viewport_h: css_vp.height,
                    },
                    &fp,
                    Some(self.styles.as_ref()),
                )
            {
                let tree_mut = Rc::make_mut(tree);
                ferrum_layout::apply_update(
                    tree_mut,
                    LayoutContext {
                        doc: &js.doc,
                        styles: &next_styles_rc,
                        fonts: &mut js.fonts,
                        images: &self.images,
                        viewport_w: css_vp.width,
                        viewport_h: css_vp.height,
                    },
                    Some(&mut js.view.text_layout),
                    plan,
                );
                js.view.text_layout.remove_entries(&tree_mut.pruned_dom_ids);
                updated = true;
            }
            if !updated {
                let next_tree = build_layout_tree(LayoutContext {
                    doc: &js.doc,
                    styles: &next_styles_rc,
                    fonts: &mut js.fonts,
                    images: &self.images,
                    viewport_w: css_vp.width,
                    viewport_h: css_vp.height,
                });
                if js.view.cascade.has_sizes()
                    && next_tree.container_sizes() != *js.view.cascade.sizes()
                {
                    js.view.cascade.update_sizes(next_tree.container_sizes());
                    js.view.styles = Rc::clone(&self.styles);
                    js.view.layout = Some(Rc::clone(tree));
                    return false;
                }
                *tree = Rc::new(next_tree);
            }
            if let Some(t) = Rc::get_mut(tree) {
                t.fingerprint = Some(fp);
            }
            self.styles = next_styles_rc;
        } else {
            Rc::make_mut(&mut self.styles).extend(layers);
        }
        if !animated_svg_roots.is_empty() {
            self.svg_cache
                .retain(|k, _| !animated_svg_roots.contains(&k.0));
            self.svg_cache_fingerprints
                .retain(|svg_id, _| !animated_svg_roots.contains(svg_id));
            if has_svg_id_target && !self.svg_cache.is_empty() {
                let cached_ids: Vec<NodeId> =
                    self.svg_cache.keys().map(|k| k.0).collect();
                let mut stale: HashSet<NodeId> = HashSet::new();
                for svg_id in cached_ids {
                    match svg_subtree_fingerprint(&js.doc, &self.styles, svg_id) {
                        Some(fp) => {
                            if self.svg_cache_fingerprints.insert(svg_id, fp) != Some(fp) {
                                stale.insert(svg_id);
                            }
                        }
                        None => {
                            self.svg_cache_fingerprints.remove(&svg_id);
                            stale.insert(svg_id);
                        }
                    }
                }
                if !stale.is_empty() {
                    self.svg_cache
                        .retain(|k, _| !stale.contains(&k.0));
                }
            }
        }
        js.acknowledge_animation();
        if !paint_only || bounds_changed {
            view::publish(js, tree, &self.styles, &mut self.elem_scroll_x, &mut self.elem_scroll_y);
        } else {
            js.view.sync_paint_styles(
                Rc::clone(&self.styles),
                js.doc.dirty_generation,
                js.doc.visual_generation,
                js.doc.layout_generation,
            );
        }
        js.view.layout = Some(Rc::clone(tree));
        if let Some(anim_nodes) = localized_anim_nodes {
            let new_styles_ptr = Rc::as_ptr(&self.styles) as usize;
            let new_layout_ptr = Rc::as_ptr(tree) as usize;
            for (entry, old_rects) in self
                .retained_scroll_bufs
                .iter_mut()
                .zip(captured_old_rects.into_iter())
            {
                entry.styles_ptr = new_styles_ptr;
                entry.layout_ptr = new_layout_ptr;
                entry.pending_old_rects.extend(old_rects);
                for &nid in &anim_nodes {
                    if !entry.pending_damage_nodes.contains(&nid) {
                        entry.pending_damage_nodes.push(nid);
                    }
                }
            }
        } else {
            self.bump_paint_epoch();
        }
        self.sync_rendered_image_animations(std::time::Instant::now());
        true
    }

    fn paint_style_differs(old: &ComputedStyle, new: &ComputedStyle) -> bool {
        if old.color != new.color
            || old.background_color != new.background_color
            || old.border_top_color != new.border_top_color
            || old.border_right_color != new.border_right_color
            || old.border_bottom_color != new.border_bottom_color
            || old.border_left_color != new.border_left_color
            || old.border_radius != new.border_radius
            || old.border_radius_len != new.border_radius_len
            || old.clip_path != new.clip_path
            || old.clip_inset != new.clip_inset
            || old.opacity != new.opacity
            || old.visibility_hidden != new.visibility_hidden
            || old.scrollbar_width != new.scrollbar_width
            || old.scrollbar_axes() != new.scrollbar_axes()
            || old.underline != new.underline
            || old.line_through != new.line_through
            || old.text_shadow != new.text_shadow
            || old.fill != new.fill
            || old.stroke != new.stroke
            || old.vector != new.vector
            || old.cursor_pointer != new.cursor_pointer
            || old.cursor != new.cursor
            || old.outline_none != new.outline_none
            || old.outline_visible != new.outline_visible
            || old.outline_width != new.outline_width
            || old.outline_color != new.outline_color
            || old.outline_offset != new.outline_offset
            || old.pointer_events_none != new.pointer_events_none
            || old.background_clip_text != new.background_clip_text
            || old.background_image_url != new.background_image_url
            || old.background_layers.len() != new.background_layers.len()
            || old.background_pattern != new.background_pattern
            || old.background_fixed != new.background_fixed
            || old.background_size != new.background_size
            || old.background_pos_x != new.background_pos_x
            || old.background_pos_y != new.background_pos_y
            || old.appearance_none != new.appearance_none
            || old.content_url != new.content_url
            || old.object_fit != new.object_fit
            || old.object_position != new.object_position
            || old.dark_color_scheme != new.dark_color_scheme
            || old.box_shadows != new.box_shadows
            || old.transforms != new.transforms
            || old.background_gradient != new.background_gradient
            || old.background_layers != new.background_layers
            || old.mask_gradients != new.mask_gradients
            || old.placeholder != new.placeholder
        {
            return true;
        }
        false
    }

    /// Fast path for `:hover`-only changes: runs O(|changed_path|) localized cascade
    /// (`StyleCache::compute_hover_delta`) and diffs only affected nodes against `self.styles`.
    /// Unchanged nodes skip layout/repaint completely (<0.1 ms on Wikipedia); paint-only
    /// changes update `LayoutTree` in-place via `update_paint_styles` without relayout.
    pub(super) fn apply_hover_styles(&mut self) {
        if !self.hover_style_dirty {
            return;
        }
        self.hover_style_dirty = false;
        let changed_hover = std::mem::take(&mut self.hover_changed_nodes);
        if self.needs_style_and_layout {
            return;
        }
        let (Some(js), Some(tree)) = (&mut self.js, &mut self.layout) else {
            self.layout_deferrable = false;
            self.needs_style_and_layout = true;
            self.needs_repaint = true;
            return;
        };
        if js.dom_mutated
            || js.view.layout.as_ref().is_none_or(|prev| !Rc::ptr_eq(prev, tree))
            || !Rc::ptr_eq(&js.view.styles, &self.styles)
            || Rc::strong_count(tree) != 2
            || Rc::strong_count(&self.styles) != 2
        {
            self.layout_deferrable = false;
            self.needs_style_and_layout = true;
            self.video_only_nodes.clear();
            self.needs_repaint = true;
            return;
        }

        let combined_sheets: Vec<Rc<Stylesheet>> =
            self.stylesheets.iter().map(|(_, s)| Rc::clone(s)).collect();
        let css_vp = MediaViewport {
            width: (self.viewport_w / self.zoom).max(120.0),
            height: (self.viewport_h / self.zoom).max(120.0),
            dark_mode: self.dark_mode,
            reduced_motion: js.reduced_motion,
        };
        js.view.sources.interaction.clone_from(&self.interaction);

        // Try O(|changed_path|) localized hover recomputation first (<0.1 ms on 15,000-node pages).
        let localized = if !changed_hover.is_empty() {
            js.view.cascade.compute_hover_delta(
                &js.doc,
                &combined_sheets,
                css_vp,
                &self.interaction,
                &changed_hover,
                &self.styles,
            )
        } else {
            Some(HashMap::new())
        };

        let used_localized_delta = localized.is_some();
        let mut delta_styles = if let Some(delta) = localized {
            delta
        } else {
            let mut full = js
                .view
                .cascade
                .compute(&js.doc, &combined_sheets, css_vp, &self.interaction);
            js.sample_animations(&mut full, &combined_sheets);
            if full.len() != self.styles.len() {
                self.layout_deferrable = false;
                self.needs_style_and_layout = true;
                self.needs_repaint = true;
                return;
            }
            full
        };

        let mut need_full = false;
        let mut needs_motion_sync = false;
        for (&nid, new_st) in &mut delta_styles {
            let Some(old_st) = self.styles.get(&nid) else {
                need_full = true;
                break;
            };
            let new_ref: &ComputedStyle = new_st;
            if std::ptr::eq(&**old_st, &**new_ref) {
                continue;
            }
            let sync_normal_lh = |old_s: Option<&ComputedStyle>, new_s: &mut ComputedStyle, fonts: &mut FontSystem| {
                if !new_s.has_normal_line_height() {
                    return;
                }
                let lh = if let Some(o) = old_s
                    && o.has_normal_line_height()
                    && o.font_family == new_s.font_family
                    && o.font_size == new_s.font_size
                    && o.font_weight == new_s.font_weight
                    && o.italic == new_s.italic
                {
                    o.line_height
                } else {
                    fonts.normal_line_height(
                        &new_s.font_family,
                        new_s.font_size,
                        new_s.font_weight,
                        new_s.italic,
                    )
                };
                if new_s.line_height != lh {
                    new_s.line_height = lh;
                }
            };
            sync_normal_lh(Some(old_st), new_st, &mut js.fonts);
            if new_st.before_block.as_ref().is_some_and(|p| p.has_normal_line_height()) {
                sync_normal_lh(
                    old_st.before_block.as_deref(),
                    new_st.before_block.as_deref_mut().unwrap(),
                    &mut js.fonts,
                );
            }
            if new_st.after_block.as_ref().is_some_and(|p| p.has_normal_line_height()) {
                sync_normal_lh(
                    old_st.after_block.as_deref(),
                    new_st.after_block.as_deref_mut().unwrap(),
                    &mut js.fonts,
                );
            }
            if new_st.first_letter.as_ref().is_some_and(|p| p.has_normal_line_height()) {
                sync_normal_lh(
                    old_st.first_letter.as_deref(),
                    new_st.first_letter.as_deref_mut().unwrap(),
                    &mut js.fonts,
                );
            }
            if new_st.first_line.as_ref().is_some_and(|p| p.has_normal_line_height()) {
                sync_normal_lh(
                    old_st.first_line.as_deref(),
                    new_st.first_line.as_deref_mut().unwrap(),
                    &mut js.fonts,
                );
            }
            if !ferrum_layout::is_paint_or_layer_only_change(old_st, new_st) {
                need_full = true;
                break;
            }
            if tree.has_typographic_pseudo_runs()
                && old_st.own_text_props != new_st.own_text_props
            {
                need_full = true;
                break;
            }
            if old_st.has_active_motion() || new_st.has_active_motion() {
                needs_motion_sync = true;
            }
        }

        if !need_full
            && used_localized_delta
            && (needs_motion_sync || js.any_node_has_active_animation(&delta_styles))
            && !js.sample_animations_for_nodes(&self.styles, &mut delta_styles, &combined_sheets)
        {
            need_full = true;
        }

        let mut changed: HashMap<NodeId, ComputedStyle> = HashMap::new();
        let mut motion_only_updates: Vec<(NodeId, ComputedStyle)> = Vec::new();
        let mut svg_affected = false;
        let mut any_transform_changed = false;
        if !need_full {
            for (&nid, new_st) in &delta_styles {
                let Some(old_st) = self.styles.get(&nid) else {
                    need_full = true;
                    break;
                };
                if std::ptr::eq(&**old_st, &**new_st) {
                    continue;
                }
                if !ferrum_layout::is_paint_or_layer_only_change(old_st, new_st) {
                    need_full = true;
                    break;
                }
                if tree.has_typographic_pseudo_runs()
                    && old_st.own_text_props != new_st.own_text_props
                {
                    need_full = true;
                    break;
                }
                if Self::paint_style_differs(old_st, new_st) {
                    if old_st.transforms != new_st.transforms {
                        any_transform_changed = true;
                    }
                    if old_st.color != new_st.color
                        || old_st.fill != new_st.fill
                        || old_st.stroke != new_st.stroke
                        || old_st.vector != new_st.vector
                        || old_st.opacity != new_st.opacity
                        || old_st.dark_color_scheme != new_st.dark_color_scheme
                    {
                        svg_affected = true;
                    }
                    changed.insert(nid, new_st.clone());
                } else if old_st.motion != new_st.motion {
                    motion_only_updates.push((nid, new_st.clone()));
                }
            }
        }

        if need_full {
            self.layout_deferrable = false;
            self.needs_style_and_layout = true;
            self.needs_repaint = true;
            return;
        }
        if changed.is_empty() {
            if !motion_only_updates.is_empty() {
                js.view.styles = Rc::default();
                Rc::make_mut(&mut self.styles).extend(motion_only_updates);
                js.view.styles = Rc::clone(&self.styles);
            }
            js.view
                .cascade
                .note_hover_committed(&js.doc, &js.view.sources.interaction);
            let visual = js.doc.visual_generation;
            let layout = js.doc.layout_generation;
            js.view.mark_interaction_styles_synced(visual, layout);
            return;
        }
        if tree.affects_typographic_pseudo_runs(&changed) {
            self.layout_deferrable = false;
            self.needs_style_and_layout = true;
            self.needs_repaint = true;
            return;
        }

        let svg_changed = svg_affected
            && !self.svg_cache.is_empty()
            && (self.svg_cache.keys().any(|k| {
                let mut cur = Some(k.0);
                while let Some(c) = cur {
                    if changed.contains_key(&c) {
                        return true;
                    }
                    cur = js.doc.nodes.get(c.0).and_then(|n| n.parent);
                }
                false
            }) || changed.keys().any(|&id| {
                // A selector can change a shape while leaving its SVG root
                // unchanged. The cached raster is stored on the root.
                let mut cur = js.doc.nodes.get(id.0).and_then(|n| n.parent);
                while let Some(node) = cur {
                    if js.doc.as_element(node).is_some_and(|el| el.tag_name == "svg") {
                        return true;
                    }
                    cur = js.doc.nodes.get(node.0).and_then(|n| n.parent);
                }
                false
            }));
        // Localized hover repaint eligibility: avoid clearing `retained_scroll_bufs`
        // (and forcing a full-page repaint!) when paint-only nodes (including cards
        // with `:hover` `box-shadow`, `outline`, `text-shadow`, and transitions) changed.
        let mut localized_hover_ok = !svg_changed
            && !any_transform_changed
            && !self.retained_scroll_bufs.is_empty()
            && self
                .retained_scroll_bufs
                .iter()
                .all(|e| e.pending_damage_nodes.len() + changed.len() <= 64)
            && changed.iter().all(|(&nid, new_st)| {
                if js.doc.as_element(nid).is_some_and(|el| {
                    matches!(el.tag_name.as_str(), "html" | "body")
                }) {
                    return false;
                }
                let Some(old_st) = self.styles.get(&nid) else {
                    return false;
                };
                if old_st.filters.is_some()
                    || new_st.filters.is_some()
                    || tree.node_paints_marker_or_overflowing_text(nid)
                {
                    return false;
                }
                let pseudo_ok =
                    |old_p: Option<&ComputedStyle>, new_p: Option<&ComputedStyle>| -> bool {
                        if old_p == new_p {
                            return true;
                        }
                        let (Some(op), Some(np)) = (old_p, new_p) else {
                            return false;
                        };
                        if op.filters.is_some()
                            || np.filters.is_some()
                            || !op.box_shadows.is_empty()
                            || !np.box_shadows.is_empty()
                            || op.position == ferrum_css::Position::Fixed
                            || np.position == ferrum_css::Position::Fixed
                        {
                            return false;
                        }
                        tree.node_clips_pseudo_children(nid)
                    };
                if !pseudo_ok(
                    old_st.before_block.as_deref(),
                    new_st.before_block.as_deref(),
                ) || !pseudo_ok(
                    old_st.after_block.as_deref(),
                    new_st.after_block.as_deref(),
                ) {
                    return false;
                }
                let affects_descendants = old_st.transforms.active()
                    || new_st.transforms.active()
                    || old_st.opacity != new_st.opacity
                    || old_st.visibility_hidden != new_st.visibility_hidden
                    || old_st.clip_rect != new_st.clip_rect
                    || old_st.clip_path != new_st.clip_path
                    || old_st.clip_inset != new_st.clip_inset
                    || old_st.has_clip_path != new_st.has_clip_path
                    || old_st.mix_blend_mode_non_normal != new_st.mix_blend_mode_non_normal
                    || old_st.has_backdrop_filter != new_st.has_backdrop_filter
                    || old_st.has_mask_image != new_st.has_mask_image
                    || old_st.mask_image_url != new_st.mask_image_url
                    || old_st.mask_gradients != new_st.mask_gradients;
                if affects_descendants && !tree.node_is_leaf_or_clipped(nid) {
                    return false;
                }
                true
            });
        let changed_ids: Vec<NodeId> = if localized_hover_ok {
            changed.keys().copied().collect()
        } else {
            Vec::new()
        };
        let mut hover_old_rects: Vec<Vec<Rect>> = Vec::new();
        if localized_hover_ok {
            let cur_elem = elem_scroll_snapshot(&self.elem_scroll_x, &self.elem_scroll_y);
            let offsets = ScrollAxes {
                x: &self.elem_scroll_x,
                y: &self.elem_scroll_y,
            };
            hover_old_rects.reserve(self.retained_scroll_bufs.len());
            for entry in &self.retained_scroll_bufs {
                if entry.elem_scroll != cur_elem {
                    localized_hover_ok = false;
                    hover_old_rects.clear();
                    break;
                }
                let entry_scale = f32::from_bits(entry.zoom_bits).max(0.1);
                let sx = f32::from_bits(entry.scroll_x_bits) / entry_scale;
                let sy = entry.scroll_y / entry_scale;
                let mut rects = Vec::with_capacity(changed_ids.len());
                for &nid in &changed_ids {
                    let outset = self
                        .styles
                        .get(&nid)
                        .map_or([6.0; 4], style_ink_outset);
                    match tree.node_viewport_rect_with_outset(nid, sx, sy, Some(&offsets), outset) {
                        Some(r) if r.width > 0.0 && r.height > 0.0 => {
                            rects.push(r);
                        }
                        Some(_) => {}
                        None => {
                            localized_hover_ok = false;
                            break;
                        }
                    }
                }
                if !localized_hover_ok {
                    hover_old_rects.clear();
                    break;
                }
                hover_old_rects.push(rects);
            }
        }

        // Release script snapshots so `Rc::make_mut` patches in place with zero clone.
        js.view.layout = None;
        js.view.styles = Rc::default();
        let bounds_changed = if any_transform_changed {
            let moved = Rc::make_mut(tree).update_layers(&changed);
            Rc::make_mut(tree).update_paint_styles_pruned(&js.doc, &changed);
            moved
        } else {
            Rc::make_mut(tree).update_paint_styles_pruned(&js.doc, &changed);
            false
        };
        let styles_mut = Rc::make_mut(&mut self.styles);
        styles_mut.extend(changed);
        styles_mut.extend(motion_only_updates);
        if svg_changed {
            self.svg_cache.clear();
            self.svg_cache_fingerprints.clear();
        }
        js.acknowledge_animation();
        if bounds_changed {
            view::publish(js, tree, &self.styles, &mut self.elem_scroll_x, &mut self.elem_scroll_y);
        } else {
            js.view.styles = Rc::clone(&self.styles);
        }
        js.view.layout = Some(Rc::clone(tree));
        js.view
            .cascade
            .note_hover_committed(&js.doc, &js.view.sources.interaction);
        let visual = js.doc.visual_generation;
        let layout = js.doc.layout_generation;
        js.view.mark_interaction_styles_synced(visual, layout);
        self.video_only_nodes.clear();
        if localized_hover_ok {
            let new_styles_ptr = Rc::as_ptr(&self.styles) as usize;
            let new_layout_ptr = Rc::as_ptr(tree) as usize;
            for (entry, old_rects) in self
                .retained_scroll_bufs
                .iter_mut()
                .zip(hover_old_rects.into_iter())
            {
                entry.styles_ptr = new_styles_ptr;
                entry.layout_ptr = new_layout_ptr;
                entry.pending_old_rects.extend(old_rects);
                for &nid in &changed_ids {
                    if !entry.pending_damage_nodes.contains(&nid) {
                        entry.pending_damage_nodes.push(nid);
                    }
                }
            }
        } else {
            self.bump_paint_epoch();
        }
        self.needs_repaint = true;
        self.sync_rendered_image_animations(std::time::Instant::now());
    }

    pub fn ensure_layout(&mut self, _fonts: &mut FontSystem) {
        self.ensure_layout_inner();
    }

    pub(super) fn ensure_layout_inner(&mut self) {
        // Adopt paint-only style patches computed while the tree was shared
        // with the script runtime. The host now owns the only handle, so the
        // retained tree is patched in place without cloning.
        let mut pending_paint_flushed = false;
        let mut pending_paint_stale = false;
        if let Some(js) = &mut self.js {
            if js.has_pending_paint_styles() {
                if self.layout.is_some() {
                    if js.flush_pending_paint_styles(&mut self.layout) {
                        if !js.view.styles.is_empty() {
                            self.styles = Rc::clone(&js.view.styles);
                            js.view.layout_styles = Rc::downgrade(&self.styles);
                        }
                        pending_paint_flushed = true;
                    } else {
                        // Deferred patches were computed for another
                        // document/layout tree and were dropped: force a fresh
                        // style/layout pass instead of keeping stale styles.
                        pending_paint_stale = true;
                    }
                } else {
                    js.clear_pending_paint_styles();
                }
            }
        }
        if pending_paint_stale {
            self.needs_style_and_layout = true;
            self.layout_deferrable = false;
            self.needs_repaint = true;
            // The view dropped its retained tree together with the stale
            // patches; drop the host handle so the full rebuild starts clean.
            self.layout = None;
        }
        if pending_paint_flushed {
            self.bump_paint_epoch();
            self.needs_repaint = true;
        }
        if !self.needs_style_and_layout && self.hover_style_dirty {
            self.apply_hover_styles();
        }
        if self.needs_style_and_layout && self.can_defer_hydration_layout() {
            self.deferred_tick_work = true;
            return;
        }
        if !self.needs_style_and_layout && self.layout.is_some() {
            if !self.js.as_ref().is_some_and(|rt| rt.animation_changed()) {
                return;
            }
            if self.refresh_animated_layers() {
                self.clamp_scroll();
                return;
            }
        }
        // Select sources now. The initial media queue opens after painting.
        // `scan_eager_images` also re-scans every `<img>` when the media
        // viewport (resize/zoom/theme/motion) or document epoch changed, so
        // responsive `<picture><source media>` picks happen before layout.
        self.scan_eager_images();
        let Some(js) = &mut self.js else {
            return;
        };
        // Image selection (srcset/picture) bumps the script-side counter
        // without passing through the tab: converge both counters so a
        // selection increment survives this synchronization.
        self.images_layout_revision = self
            .images_layout_revision
            .max(js.view.images_layout_revision);
        js.view.images_layout_revision = self.images_layout_revision;

        let style_t0 = std::time::Instant::now();
        // Re-collect live `<style>` and `<link rel="stylesheet">` tags in exact DOM document order!
        js.view.sources.set_external(&self.external_stylesheets);
        let css_vp = MediaViewport {
            width: (self.viewport_w / self.zoom).max(120.0),
            height: (self.viewport_h / self.zoom).max(120.0),
            dark_mode: self.dark_mode,
            reduced_motion: js.reduced_motion,
        };
        let combined_sheets = js.view.sources.collect_at(&js.doc, self.js_enabled, js.csp.as_ref(), css_vp);
        let sheets_changed = combined_sheets.len() != self.stylesheets.len()
            || combined_sheets.iter().zip(&self.stylesheets)
                .any(|(sheet, (_, old))| !Rc::ptr_eq(sheet, old));
        if sheets_changed {
            self.stylesheets.clear();
            self.stylesheets.extend(combined_sheets.iter().cloned().enumerate());
            self.has_hover_rules = Self::compute_stylesheets_use_hover(&self.stylesheets);
        }
        self.hover_style_dirty = false;
        self.hover_changed_nodes.clear();

        // Preserve rasterized inline `<svg>` cache across `ensure_layout` unless
        // stylesheets or color-scheme changed; per-SVG DOM/style mutations are
        // selectively pruned below once `self.styles` is updated (and `current_color`
        // is part of the cache key).
        if sheets_changed || self.svg_cache_dark_mode != self.dark_mode {
            self.svg_cache.clear();
            self.svg_cache_fingerprints.clear();
            self.svg_cache_dark_mode = self.dark_mode;
        }
        let mut measured = js.view.take_prepared(
            &js.doc, &combined_sheets, css_vp, &self.interaction,
        );
        let mut paint_only_applied =
            measured.is_some() && js.view.take_paint_only_prepared();
        js.view.sources.interaction.clone_from(&self.interaction);
        let prev_styles = self.styles.clone();
        self.styles = if measured.is_some() {
            Rc::clone(&js.view.styles)
        } else {
            let mut styles = js.view.cascade.compute(
                &js.doc, &combined_sheets, css_vp, &self.interaction,
            );
            js.settle_styles(&mut styles, &combined_sheets);
            Rc::new(styles)
        };
        if !self.svg_cache.is_empty() {
            let mut live_svgs: HashSet<NodeId> = HashSet::with_capacity(self.svg_cache.len());
            for k in self.svg_cache.keys() {
                live_svgs.insert(k.0);
            }
            self.svg_cache_fingerprints
                .retain(|id, _| live_svgs.contains(id));
            let mut stale: HashSet<NodeId> = HashSet::new();
            for svg_id in live_svgs {
                match svg_subtree_fingerprint(&js.doc, &self.styles, svg_id) {
                    Some(fp) => {
                        let prev = self.svg_cache_fingerprints.insert(svg_id, fp);
                        if prev != Some(fp) {
                            stale.insert(svg_id);
                        }
                    }
                    None => {
                        self.svg_cache_fingerprints.remove(&svg_id);
                        stale.insert(svg_id);
                    }
                }
            }
            if !stale.is_empty() {
                self.svg_cache
                    .retain(|k, _| !stale.contains(&k.0));
                self.svg_cache_fingerprints
                    .retain(|id, _| !stale.contains(id));
            }
        } else if !self.svg_cache_fingerprints.is_empty() {
            self.svg_cache_fingerprints.clear();
        }
        let measured_faces = measured.as_ref().map(|_| js.fonts.web_faces().clone());
        let pending_font_fetches = self.font_set.resolve(
            js, &self.styles, &combined_sheets, css_vp, &self.resolve_base_url,
        );

        // Resource selection must still run on every new cascade. A font
        // may have just become available or stopped matching a CSS range.
        if measured_faces.is_some_and(|faces| &faces != js.fonts.web_faces()) {
            measured = None;
        }

        let mut style_elapsed_us = style_t0.elapsed().as_micros().min(u32::MAX as u128) as u32;
        let mut layout_elapsed_us = 0u32;
        if measured.is_none() {
            let lh_t0 = std::time::Instant::now();
            if js.view.cascade.line_height_epoch() != Some(js.fonts.metrics_epoch())
                || js.animations_affect_font_metrics()
            {
                ferrum_layout::resolve_line_heights(Rc::make_mut(&mut self.styles), &mut js.fonts);
            }
            style_elapsed_us = style_elapsed_us
                .saturating_add(lh_t0.elapsed().as_micros().min(u32::MAX as u128) as u32);
            if js.view.cascade.has_sizes() || js.view.cascade.has_container_type() {
                let paint_only_candidate = self.layout.is_some()
                    && js.paint_only_layout_candidate(
                        &self.layout,
                        prev_styles.as_ref(),
                        &self.styles,
                        &combined_sheets,
                        &self.interaction,
                        css_vp,
                    );
                if !paint_only_candidate {
                    // Select background and mask resources from the *matching*
                    // container rules, not a provisional viewport-only style.
                    // Paint-only passes can skip the eager full loop: container
                    // sizes cannot change, and the retained tree is patched
                    // after resource selection.
                    let lay_t0 = std::time::Instant::now();
                    if self.layout.is_some()
                        && let Some(tree) = try_incremental_layout(
                            js,
                            &mut self.layout,
                            &prev_styles,
                            &mut self.styles,
                            &self.images,
                            &self.interaction,
                            &combined_sheets,
                            css_vp,
                        )
                    {
                        measured = Some(tree);
                    } else {
                        measured = Some(js.layout_with_containers(
                            &mut self.styles, &combined_sheets, css_vp, Some(&self.images),
                        ));
                    }
                    layout_elapsed_us = layout_elapsed_us.saturating_add(
                        lay_t0.elapsed().as_micros().min(u32::MAX as u128) as u32,
                    );
                }
            }
        }

        // Fetch CSS `background-image: url(...)` (all layers), `mask-image: url(...)`,
        // and generated `content: url(...)` assets (including `::before` / `::after` and `data:`/`blob:` URIs).
        let mut pending_bg_fetches: Vec<(String, Url)> = Vec::new();
        let mut css_img_urls: Vec<String> = Vec::new();
        let mut remember = |url: &str| {
            if !self.fetched_bg_urls.contains(url) && !self.images.contains_key(url) {
                css_img_urls.push(url.to_owned());
            }
        };
        let mut collect_style_urls = |s: &ComputedStyle| {
            for u in s.background_image_urls() {
                remember(u);
            }
            if let Some(ref u) = s.mask_image_url {
                remember(u);
            }
            if let Some(ref u) = s.content_url {
                remember(u);
            }
        };
        let scan_css_urls = !js.view.cascade.summary_valid()
            || js.view.cascade.has_image_assets();
        if scan_css_urls {
            for st in self.styles.values() {
                collect_style_urls(st);
                if let Some(ref b) = st.before_block {
                    collect_style_urls(b);
                }
                if let Some(ref a) = st.after_block {
                    collect_style_urls(a);
                }
                if let Some(ref p) = st.progress_webkit {
                    if let Some(ref ps) = p.bar {
                        collect_style_urls(ps.as_ref());
                    }
                    if let Some(ref ps) = p.value {
                        collect_style_urls(ps.as_ref());
                    }
                }
                if let Some(ref m) = st.meter_webkit {
                    for ps in [
                        &m.bar,
                        &m.optimum_value,
                        &m.suboptimum_value,
                        &m.even_less_good_value,
                    ]
                    .into_iter()
                    .flatten()
                    {
                        collect_style_urls(ps.as_ref());
                    }
                }
            }
        }
        let mut pending_inline_imgs: Vec<(String, Vec<u8>, Option<String>)> = Vec::new();
        for bg_raw in css_img_urls {
            if self.fetched_bg_urls.len() >= 512 {
                break;
            }
            if !self.images.contains_key(&bg_raw) && self.fetched_bg_urls.insert(bg_raw.clone()) {
                let low_bg = bg_raw.trim_start().to_ascii_lowercase();
                let parsed = if low_bg.starts_with("data:") || low_bg.starts_with("blob:") {
                    Url::parse_subresource(&bg_raw)
                } else {
                    self.resolve_base_url.join_subresource(&bg_raw)
                };
                match parsed {
                    Ok(u) => {
                        let allowed = !u.scheme.eq_ignore_ascii_case("javascript")
                            && self
                                .csp
                                .as_ref()
                                .map(|p| p.allows_url("img-src", &self.url, &u))
                                .unwrap_or(true);
                        if allowed {
                            if u.scheme == "data" {
                                match self.http.send(HttpRequest::get(u)) {
                                    Ok(resp) => pending_inline_imgs.push((bg_raw, resp.body, None)),
                                    Err(err) if js.console.len() < 512 => {
                                        js.console.push(ConsoleEntry {
                                            level: LogLevel::Warn,
                                            text: format!("CSS data: URL load failed: {err}"),
                                        });
                                    }
                                    Err(_) => {}
                                }
                            } else if u.scheme == "blob" {
                                match js.lookup_blob_bytes(&u) {
                                    Some(bytes) => {
                                        pending_inline_imgs.push((bg_raw, bytes, Some(u.to_string())));
                                    }
                                    None if js.console.len() < 512 => {
                                        js.console.push(ConsoleEntry {
                                            level: LogLevel::Warn,
                                            text: format!("CSS blob: image not found: {u}"),
                                        });
                                    }
                                    None => {}
                                }
                            } else {
                                pending_bg_fetches.push((bg_raw, u));
                            }
                        } else if js.console.len() < 512 {
                            js.console.push(ConsoleEntry {
                                level: LogLevel::Warn,
                                text: format!("CSP blocked img-src: {u}"),
                            });
                        }
                    }
                    Err(err) if js.console.len() < 512 => {
                        js.console.push(ConsoleEntry {
                            level: LogLevel::Warn,
                            text: format!(
                                "CSS image URL parse failed ({}): {err}",
                                bg_raw.chars().take(120).collect::<String>()
                            ),
                        });
                    }
                    Err(_) => {}
                }
            }
        }
        if !pending_inline_imgs.is_empty() {
            let decoded_inline = if pending_inline_imgs.len() >= 2 {
                pool::TabPool::assets().parallel_map(
                    pending_inline_imgs,
                    |(key, bytes, blob_url)| {
                        let res = decode_image_resource(&bytes).map(|img| {
                            img.prewarm_mip_pyramid();
                            img
                        });
                        (key, blob_url, res)
                    },
                )
            } else {
                pending_inline_imgs
                    .into_iter()
                    .map(|(key, bytes, blob_url)| {
                        let res = decode_image_resource(&bytes).map(|img| {
                            if img.width >= 256 || img.height >= 256 {
                                img.prewarm_mip_pyramid();
                            }
                            img
                        });
                        (key, blob_url, res)
                    })
                    .collect()
            };
            for (bg_raw, blob_url, res) in decoded_inline {
                match res {
                    Ok(mut img) => {
                        if img.is_animated() {
                            let idx = self
                                .image_animations
                                .register(&img, std::time::Instant::now());
                            img.set_frame_index(idx);
                        }
                        js.images.insert(bg_raw.clone(), img.clone());
                        self.images_layout_revision = self.images_layout_revision.wrapping_add(1);
                        self.images.insert(bg_raw, img);
                        measured = None;
                    }
                    Err(err) if js.console.len() < 512 => {
                        let text = match blob_url {
                            Some(u) => format!("CSS blob: image decode failed ({u}): {err}"),
                            None => format!("CSS data: image decode failed: {err}"),
                        };
                        js.console.push(ConsoleEntry {
                            level: LogLevel::Warn,
                            text,
                        });
                    }
                    Err(_) => {}
                }
            }
        }

        // Scan DOM for dynamically inserted `<img>`, `<object>`, and `<script src>` elements
        let mut pending_img_fetches: Vec<(String, Url)> = Vec::new();
        let mut pending_sprites = Vec::new();
        for (nid,_) in js.doc.active_elements(self.js_enabled) {
            let Some(el) = js.doc.as_element(nid) else {
                continue;
            };
            match el.tag_name.as_str() {
                "img" => {}
                "input"
                    if el
                        .get_attr("type")
                        .is_some_and(|t| t.eq_ignore_ascii_case("image")) =>
                {
                    if let Some(src) = el.get_attr("src").filter(|s| !s.trim().is_empty())
                        && !self.images.contains_key(src)
                        && self.fetched_img_urls.len() < 1024
                        && self.fetched_img_urls.insert(src.to_owned())
                        && let Ok(u) = self.resolve_base_url.join_subresource(src)
                    {
                        let allowed = !u.scheme.eq_ignore_ascii_case("javascript")
                            && self
                                .csp
                                .as_ref()
                                .is_none_or(|p| p.allows_url("img-src", &self.url, &u));
                        if allowed {
                            if u.scheme == "data" {
                                if let Ok(resp) = self.http.send(HttpRequest::get(u))
                                    && let Ok(mut img) = decode_image_resource(&resp.body)
                                {
                                    if img.is_animated() {
                                        let idx = self
                                            .image_animations
                                            .register(&img, std::time::Instant::now());
                                        img.set_frame_index(idx);
                                    }
                                    measured = None;
                                    js.images.insert(src.to_owned(), img.clone());
                                    self.images_layout_revision = self.images_layout_revision.wrapping_add(1);
                                    self.images.insert(src.to_owned(), img);
                                }
                            } else if u.scheme == "blob" {
                                if let Some(bytes) = js.lookup_blob_bytes(&u)
                                    && let Ok(mut img) = decode_image_resource(&bytes)
                                {
                                    if img.is_animated() {
                                        let idx = self
                                            .image_animations
                                            .register(&img, std::time::Instant::now());
                                        img.set_frame_index(idx);
                                    }
                                    measured = None;
                                    js.images.insert(src.to_owned(), img.clone());
                                    self.images_layout_revision = self.images_layout_revision.wrapping_add(1);
                                    self.images.insert(src.to_owned(), img);
                                }
                            } else if matches!(u.scheme.as_str(), "http" | "https")
                                || (u.scheme == "file" && self.url.allows_navigation_to(&u))
                            {
                                pending_img_fetches.push((src.to_owned(), u));
                            }
                        }
                    }
                }
                "use" if el.namespace == ferrum_html::Namespace::Svg => {
                    if self.frames.context.as_ref().is_none_or(|ctx| !ctx.opaque)
                        && self.popup_sandbox.is_none_or(|sb| sb.allow_same_origin)
                    {
                        js.view.svg_sprites = Rc::default();
                        let req = images::sprite_request(
                            Rc::make_mut(&mut self.svg_sprites), el, &self.resolve_base_url, &self.url, js.csp.as_ref(),
                        );
                        js.view.svg_sprites = Rc::clone(&self.svg_sprites);
                        if let Some(req) = req {
                            pending_sprites.push(req);
                        }
                    }
                }
                "image" if el.namespace == ferrum_html::Namespace::Svg => {
                    if let Some(href) = el
                        .get_attr("href")
                        .or_else(|| el.get_attr("xlink:href"))
                        .filter(|s| !s.trim().is_empty())
                        && !self.images.contains_key(href)
                        && self.fetched_img_urls.len() < 1024
                        && self.fetched_img_urls.insert(href.to_owned())
                        && let Ok(u) = self.resolve_base_url.join_subresource(href)
                    {
                        let allowed = !u.scheme.eq_ignore_ascii_case("javascript")
                            && self
                                .csp
                                .as_ref()
                                .is_none_or(|p| p.allows_url("img-src", &self.url, &u));
                        if allowed {
                            if u.scheme == "data" {
                                if let Ok(resp) = self.http.send(HttpRequest::get(u))
                                    && let Ok(mut img) = decode_image_resource(&resp.body)
                                {
                                    if img.is_animated() {
                                        let idx = self
                                            .image_animations
                                            .register(&img, std::time::Instant::now());
                                        img.set_frame_index(idx);
                                    }
                                    measured = None;
                                    js.images.insert(href.to_owned(), img.clone());
                                    self.images_layout_revision = self.images_layout_revision.wrapping_add(1);
                                    self.images.insert(href.to_owned(), img);
                                }
                            } else if u.scheme == "blob" {
                                if let Some(bytes) = js.lookup_blob_bytes(&u)
                                    && let Ok(mut img) = decode_image_resource(&bytes)
                                {
                                    if img.is_animated() {
                                        let idx = self
                                            .image_animations
                                            .register(&img, std::time::Instant::now());
                                        img.set_frame_index(idx);
                                    }
                                    measured = None;
                                    js.images.insert(href.to_owned(), img.clone());
                                    self.images_layout_revision = self.images_layout_revision.wrapping_add(1);
                                    self.images.insert(href.to_owned(), img);
                                }
                            } else if matches!(u.scheme.as_str(), "http" | "https")
                                || (u.scheme == "file" && self.url.allows_navigation_to(&u))
                            {
                                pending_img_fetches.push((href.to_owned(), u));
                            }
                        }
                    }
                }
                "object" => {
                    if let Some(data) = el.get_attr("data").filter(|s| !s.trim().is_empty())
                        && !self.images.contains_key(data)
                        && self.fetched_img_urls.len() < 160
                        && self.fetched_img_urls.insert(data.to_owned())
                        && let Ok(u) = self.resolve_base_url.join(data)
                    {
                        if u.scheme == "data" {
                            if let Ok(resp) = self.http.send(HttpRequest::get(u))
                                && resp
                                    .content_type()
                                    .unwrap_or("")
                                    .to_ascii_lowercase()
                                    .starts_with("image/")
                                && let Ok(mut img) = decode_image_resource(&resp.body)
                            {
                                if img.is_animated() {
                                    let idx = self
                                        .image_animations
                                        .register(&img, std::time::Instant::now());
                                    img.set_frame_index(idx);
                                }
                                measured=None;
                                js.images.insert(data.to_owned(), img.clone());
                                self.images_layout_revision = self.images_layout_revision.wrapping_add(1);
                                self.images.insert(data.to_owned(), img);
                            }
                        } else if u.scheme == "blob" {
                            if let Some(bytes) = js.lookup_blob_bytes(&u)
                                && let Ok(mut img) = decode_image_resource(&bytes)
                            {
                                if img.is_animated() {
                                    let idx = self
                                        .image_animations
                                        .register(&img, std::time::Instant::now());
                                    img.set_frame_index(idx);
                                }
                                measured=None;
                                js.images.insert(data.to_owned(), img.clone());
                                self.images_layout_revision = self.images_layout_revision.wrapping_add(1);
                                self.images.insert(data.to_owned(), img);
                            }
                        } else if matches!(u.scheme.as_str(), "http" | "https") {
                            pending_img_fetches.push((data.to_owned(), u));
                        }
                    }
                }
                _ => {}
            }
        }

        let lay_t1 = std::time::Instant::now();
        // Paint-only fast path: profile/class/style mutations that only alter
        // paint properties (colors, backgrounds, shadows, opacity, custom
        // properties feeding them) must not run layout or rebuild boxes.
        // The script-side tree is patched in place and geometry stays valid.
        if measured.is_none() && !paint_only_applied {
            paint_only_applied = js.try_apply_paint_only_layout(
                &mut self.layout,
                prev_styles.as_ref(),
                Rc::clone(&self.styles),
                &combined_sheets,
                &self.interaction,
                css_vp,
            );
        }
        let mut tree = match measured {
            Some(t) => t,
            None if paint_only_applied => Rc::clone(
                self.layout
                    .as_ref()
                    .expect("paint-only update keeps the retained tree"),
            ),
            None => {
                if let Some(updated) = try_incremental_layout(
                    js, &mut self.layout, &prev_styles, &mut self.styles, &self.images,
                    &self.interaction, &combined_sheets, css_vp,
                ) {
                    updated
                } else {
                    js.layout_with_containers(
                        &mut self.styles, &combined_sheets, css_vp, Some(&self.images),
                    )
                }
            }
        };
        if paint_only_applied {
            js.acknowledge_animation();
        } else {
            // Adopted trees already carry their pass fingerprint; fresh full
            // builds record this pass's inputs so the next pass can update.
            if tree.fingerprint.is_none()
                && let Some(t) = Rc::get_mut(&mut tree)
            {
                t.fingerprint = Some(layout_fingerprint(
                    js, &self.styles, &self.images, &self.interaction, &combined_sheets, css_vp,
                ));
            }
            js.acknowledge_animation();
            view::publish(js, &tree, &self.styles, &mut self.elem_scroll_x, &mut self.elem_scroll_y);
            js.view.svg_sprites = Rc::clone(&self.svg_sprites);
            js.view.layout = Some(Rc::clone(&tree));
            js.sync_in_heap_frame_viewports();
        }
        let lay_elapsed_us = lay_t1.elapsed().as_micros().min(u32::MAX as u128) as u32;
        if paint_only_applied {
            // Patching paint styles is style work: keep the layout stage at zero.
            style_elapsed_us = style_elapsed_us.saturating_add(lay_elapsed_us);
        } else {
            layout_elapsed_us = layout_elapsed_us.saturating_add(lay_elapsed_us);
        }
        let styled_len = self.styles.len();
        let boxes_len = tree.node_bounds.len();
        if style_elapsed_us >= ferrum_js::SLOW_FRAME_THRESHOLD_US {
            js.record_external_long_task(
                ferrum_js::PerfStage::Style,
                style_elapsed_us,
                format!("Style cascade ({styled_len} nodes)"),
            );
        }
        if layout_elapsed_us >= ferrum_js::SLOW_FRAME_THRESHOLD_US {
            js.record_external_long_task(
                ferrum_js::PerfStage::Layout,
                layout_elapsed_us,
                format!("Layout ({boxes_len} boxes)"),
            );
        }
        self.telemetry.style_us = style_elapsed_us;
        self.telemetry.layout_us = layout_elapsed_us;
        self.telemetry.cum_style_us = self
            .telemetry
            .cum_style_us
            .wrapping_add(u64::from(style_elapsed_us));
        self.telemetry.cum_layout_us = self
            .telemetry
            .cum_layout_us
            .wrapping_add(u64::from(layout_elapsed_us));
        self.telemetry.style_recalcs = self.telemetry.style_recalcs.saturating_add(1);
        if !paint_only_applied {
            self.telemetry.layout_passes = self.telemetry.layout_passes.saturating_add(1);
        }
        self.telemetry_seq = self.telemetry_seq.wrapping_add(1);
        self.layout = Some(tree);
        self.has_fixed_bg = if js.view.cascade.summary_valid() {
            js.view.cascade.has_fixed_background()
        } else {
            self.styles.values().any(|s| s.has_fixed_background())
        };
        self.progress_animation_active =
            self.page_visible && self.visible_indeterminate_progress();
        self.pointer.request_retest();
        self.needs_style_and_layout = false;
        self.layout_deferrable = false;
        self.last_full_layout_at = Some(std::time::Instant::now());
        self.bump_paint_epoch();
        self.clamp_scroll();
        if let Some((x, y)) = self.restore_scroll.take() {
            self.pending_fragment = None;
            self.scroll_x = x * self.zoom;
            self.scroll_y = y * self.zoom;
            self.clamp_scroll();
        } else if let Some(frag) = self.pending_fragment.take() {
            self.scroll_to_fragment(&frag);
            if let Some(js) = &mut self.js {
                let pos = (self.scroll_x / self.zoom, self.scroll_y / self.zoom);
                if js.scroll_pos != pos {
                    js.scroll_pos = pos;
                    view::notify(js, None);
                }
            }
        }
        let referrer = self.url.clone();
        for req in pending_sprites {
            self.spawn_net_task(req, NetResourceKind::SvgSprite);
        }
        self.scan_dynamic_links();
        for font_url in pending_font_fetches {
            self.spawn_net_task(
                HttpRequest::subresource_get(font_url, &referrer),
                NetResourceKind::WebFont,
            );
        }
        for (raw_src, img_url) in pending_bg_fetches {
            let mut req = HttpRequest::subresource_get(img_url, &referrer);
            req.headers.push((
                String::from("Accept"),
                String::from("image/webp,image/png,image/jpeg,image/gif,image/svg+xml,image/*;q=0.8,*/*;q=0.5"),
            ));
            self.spawn_net_task(req, NetResourceKind::Image { raw_src });
        }
        // `scan_eager_images` already selected every affected `<img>`
        // (including responsive `<picture><source media>` picks when the media
        // viewport changed) before style/layout; no post-layout full pass is
        // needed.
        self.font_set.clear_coalesced();
        self.nearby_images();
        self.sync_rendered_image_animations(std::time::Instant::now());
        for (raw_src, img_url) in pending_img_fetches {
            let mut req = HttpRequest::subresource_get(img_url, &referrer);
            req.headers.push((
                String::from("Accept"),
                String::from("image/webp,image/png,image/jpeg,image/gif,image/svg+xml,image/*;q=0.8,*/*;q=0.5"),
            ));
            self.spawn_net_task(req, NetResourceKind::Image { raw_src });
        }

    }

    fn blocks_scripts(js: &JsRuntime, id: NodeId) -> bool {
        if js.doc.tree_root(id) != js.doc.root() {
            return false;
        }
        let Some(el) = js.doc.as_element(id) else { return false };
        if el.tag_name == "link" && !el.get_attr("rel").is_some_and(|rel| {
            rel.split_ascii_whitespace().any(|v| v.eq_ignore_ascii_case("stylesheet"))
                && !rel.split_ascii_whitespace().any(|v| v.eq_ignore_ascii_case("alternate"))
        }) {
            return false;
        }
        ferrum_js::view::StyleSources::active(el, MediaViewport {
            width: js.viewport_size.0.max(120.),
            height: js.viewport_size.1.max(120.),
            dark_mode: js.dark_mode,
            reduced_motion: js.reduced_motion,
        })
    }

    /// Starts stylesheet requests whose media query does not match once the
    /// parser-blocking scripts before the link have executed, like the
    /// parser reaching the link after those scripts (Chrome 159,
    /// WPT preloader-link-media).
    fn spawn_deferred_media_css(&mut self) {
        if self.deferred_media_css.is_empty() {
            return;
        }
        let done = if self.js_enabled {
            self.parser_barriers_done
        } else {
            usize::MAX
        };
        let mut released = Vec::new();
        let mut index = 0;
        while index < self.deferred_media_css.len() {
            if self.deferred_media_css[index].after_barriers <= done {
                released.push(self.deferred_media_css.remove(index));
            } else {
                index += 1;
            }
        }
        for entry in released {
            let request = if let Some(link) = entry.link_nid
                && let Some(js) = &self.js
            {
                js.element_request(link, entry.url.clone(), ferrum_net::ResourceKind::Style, false)
            } else {
                HttpRequest::subresource_get(entry.url.clone(), &self.url)
            };
            self.spawn_net_task(
                request,
                NetResourceKind::Stylesheet {
                    order_idx: entry.order_idx,
                    link_nid: entry.link_nid,
                    owner: entry.owner,
                },
            );
        }
    }

    fn spawn_pending_dynamic_scripts(&mut self) {
        if !self.js_enabled {
            return;
        }
        let written = self
            .js
            .as_mut()
            .map(|js| std::mem::take(&mut js.written_scripts))
            .unwrap_or_default();
        for ws in written {
            match ws {
                ferrum_js::vm::PendingWrittenScript::External { node, request } => {
                    let seq = self.next_script_seq;
                    self.next_script_seq += 1;
                    self.ordered_scripts
                        .push_back(PendingScript::External { seq, nid: node });
                    self.spawn_net_task(
                        request,
                        NetResourceKind::ExternalScript {
                            order_id: Some(seq),
                            script_nid: node,
                            parser_inserted: true,
                        },
                    );
                }
                ferrum_js::vm::PendingWrittenScript::Inline { node, code } => {
                    self.ordered_scripts.push_back(PendingScript::Inline {
                        nid: node,
                        code,
                        pre_parsed: None,
                    });
                }
            }
        }
        let dynamic = self
            .js
            .as_mut()
            .map(|js| std::mem::take(&mut js.pending_scripts))
            .unwrap_or_default();
        for pending in dynamic {
            let order_id = if pending.ordered {
                let owner_doc = self
                    .js
                    .as_ref()
                    .and_then(|js| js.doc.nodes.get(pending.node.0))
                    .map_or(0, |n| n.owner_doc.0);
                let seq = self.next_script_seq;
                self.next_script_seq += 1;
                self.dynamic_ordered_scripts
                    .entry(owner_doc)
                    .or_default()
                    .push_back((seq, pending.node));
                Some(seq)
            } else {
                None
            };
            self.spawn_net_task(
                pending.request,
                NetResourceKind::ExternalScript {
                    order_id,
                    script_nid: pending.node,
                    parser_inserted: false,
                },
            );
        }
    }

    fn run_external_script(
        js: &mut JsRuntime,
        nid: NodeId,
        ready: ReadyScript,
        parser_blocking: bool,
    ) {
        if ferrum_js::Interrupt::requested() {
            return;
        }
        let stream_token = js.begin_written_script_write(nid);
        if !js.script_can_execute_in_current_doc(nid) {
            if !ferrum_js::Interrupt::requested() {
                js.finish_child_external_script(nid);
            }
            js.finish_written_script_write(stream_token);
            return;
        }
        let Some(prev_realm) = js.enter_script_node_realm(nid) else {
            if !ferrum_js::Interrupt::requested() {
                js.finish_child_external_script(nid);
            }
            js.finish_written_script_write(stream_token);
            return;
        };
        // A parser-blocking script (including its load event and microtask
        // checkpoint) makes document.open() on its document a no-op; close
        // events and the stream tail resumed below run outside that scope.
        if parser_blocking {
            js.begin_parser_script(nid);
        }
        match ready {
            ReadyScript::PreParsed(parsed, muted) => {
                let saved_cs = js.push_current_script(Some(nid));
                let _ = js.eval_external_script(parsed, muted);
                js.pop_current_script(saved_cs);
                js.clear_write_cursor(nid);
                // The eval's checkpoint can yield with Promise jobs still
                // pending under a bounded loading budget; deliver this
                // script's event only after they finish, as the previous
                // unbounded checkpoints did.
                // One bounded checkpoint slice, like the previous cap of
                // 4096 jobs: finish ordinary chains before the event, but
                // always return to the host scheduler instead of draining
                // self-replenishing chains synchronously.
                if js.has_drainable_microtask_checkpoint() {
                    js.drain_microtasks();
                }
                if !ferrum_js::Interrupt::requested() {
                    let _ = dispatch_dom_event(
                        js,
                        Some(nid),
                        DomEventInit {
                            event_type: String::from("load"),
                            bubbles: false,
                            ..Default::default()
                        },
                    );
                }
            }
            ReadyScript::Source { code, url, muted } => {
                let saved_cs = js.push_current_script(Some(nid));
                let parsed = ferrum_js::pre_parse_script_with_budget(
                    &code,
                    Some(&url),
                    js.ast_budget(),
                );
                let _ = js.eval_external_script(parsed, muted);
                js.pop_current_script(saved_cs);
                js.clear_write_cursor(nid);
                // One bounded checkpoint slice, like the previous cap of
                // 4096 jobs: finish ordinary chains before the event, but
                // always return to the host scheduler instead of draining
                // self-replenishing chains synchronously.
                if js.has_drainable_microtask_checkpoint() {
                    js.drain_microtasks();
                }
                if !ferrum_js::Interrupt::requested() {
                    let _ = dispatch_dom_event(
                        js,
                        Some(nid),
                        DomEventInit {
                            event_type: String::from("load"),
                            bubbles: false,
                            ..Default::default()
                        },
                    );
                }
            }
            ReadyScript::Failed(reason) => {
                if let Some(text) = reason
                    && js.console.len() < 512
                {
                    js.console.push(ConsoleEntry {
                        level: LogLevel::Warn,
                        text,
                    });
                }
                let _ = dispatch_dom_event(
                    js,
                    Some(nid),
                    DomEventInit {
                        event_type: String::from("error"),
                        bubbles: false,
                        ..Default::default()
                    },
                );
            }
        }
        if parser_blocking {
            js.end_parser_script();
        }
        js.leave_realm(prev_realm);
        if !ferrum_js::Interrupt::requested() {
            js.finish_child_external_script(nid);
        }
        js.finish_written_script_write(stream_token);
    }

    /// Executes ready parser-inserted blocking, deferred, and ordered dynamic `<script>` elements
    /// in strict HTML5 order, firing `script.onload` / `script.onerror` on each and
    /// `DOMContentLoaded` + `window.load` once drained.
    fn flush_ordered_scripts_budgeted(&mut self, deadline: Option<std::time::Instant>) {
        if self.js.is_none() {
            return;
        }
        let mut ran_any = false;
        let mut written_net: Vec<(HttpRequest, NetResourceKind)> = Vec::new();
        {
            let Some(js) = &mut self.js else {
                return;
            };
            while let Some(front) = self.ordered_scripts.front() {
                if ferrum_js::Interrupt::requested() {
                    break;
                }
                let ready = match front {
                    PendingScript::WaitForStyles(through) => !self.blocking_styles.iter()
                        .any(|&(order, id)| order <= *through && Self::blocks_scripts(js, id)),
                    PendingScript::Inline { .. } => true,
                    PendingScript::External { seq, .. } => self.scripts_ready.contains_key(seq),
                };
                if !ready {
                    break;
                }
                // A bounded loading checkpoint can yield with Promise jobs
                // still pending; the next script must not overtake them and
                // observe partially updated state. Defer it to the next
                // pass instead.
                if js.has_drainable_microtask_checkpoint() {
                    self.deferred_tick_work = true;
                    break;
                }
                if ran_any && deadline.is_some_and(|d| std::time::Instant::now() >= d) {
                    self.deferred_tick_work = true;
                    break;
                }
                let barrier_static: bool;
                match self.ordered_scripts.pop_front().unwrap() {
                    PendingScript::WaitForStyles(_) => {
                        if self.pending_barrier_completion {
                            self.pending_barrier_completion = false;
                            self.parser_barriers_done += 1;
                        }
                        continue;
                    }
                    PendingScript::Inline {
                        nid,
                        code,
                        pre_parsed,
                    } => {
                        if js.script_can_execute_in_current_doc(nid) {
                            // Keep the parser barrier, not a blocking receive on
                            // the thread that paints and dispatches page input.
                            let parsed = match pre_parsed.as_ref().map(Receiver::try_recv) {
                                Some(Ok(parsed)) => Some(parsed),
                                Some(Err(mpsc::TryRecvError::Empty)) => {
                                    self.ordered_scripts.push_front(PendingScript::Inline {
                                        nid, code, pre_parsed,
                                    });
                                    break;
                                }
                                // Fall back to local parsing if a pool job failed.
                                Some(Err(mpsc::TryRecvError::Disconnected)) | None => None,
                            };
                            if self.pending_barrier_completion
                                && self.static_parser_barriers.contains(&nid)
                            {
                                self.pending_barrier_completion = false;
                                self.parser_barriers_done += 1;
                            }
                            barrier_static = self.static_parser_barriers.remove(&nid);
                            let saved_cs = js.push_current_script(Some(nid));
                            js.begin_parser_script(nid);
                            if let Some(parsed) = parsed {
                                let _ = js.eval_pre_parsed_result(parsed);
                            } else {
                                let _ = js.eval_script(&code);
                            }
                            js.end_parser_script();
                            js.pop_current_script(saved_cs);
                        } else {
                            if self.pending_barrier_completion
                                && self.static_parser_barriers.contains(&nid)
                            {
                                self.pending_barrier_completion = false;
                                self.parser_barriers_done += 1;
                            }
                            barrier_static = self.static_parser_barriers.remove(&nid);
                        }
                        js.clear_write_cursor(nid);
                        ran_any = true;
                    }
                    PendingScript::External { seq, nid } => {
                        let ready = self
                            .scripts_ready
                            .remove(&seq)
                            .unwrap_or(ReadyScript::Failed(None));
                        if self.pending_barrier_completion
                            && self.static_parser_barriers.contains(&nid)
                        {
                            self.pending_barrier_completion = false;
                            self.parser_barriers_done += 1;
                        }
                        barrier_static = self.static_parser_barriers.remove(&nid);
                        Self::run_external_script(js, nid, ready, true);
                        ran_any = true;
                    }
                }
                let wrote_scripts = !js.written_scripts.is_empty();
                if barrier_static {
                    if wrote_scripts {
                        self.pending_barrier_completion = true;
                    } else {
                        self.parser_barriers_done += 1;
                    }
                }
                if wrote_scripts {
                    let newly_written = std::mem::take(&mut js.written_scripts);
                    let mut prepended = Vec::with_capacity(newly_written.len());
                    for ws in newly_written {
                        match ws {
                            ferrum_js::vm::PendingWrittenScript::External { node, request } => {
                                let seq = self.next_script_seq;
                                self.next_script_seq += 1;
                                prepended.push(PendingScript::External { seq, nid: node });
                                written_net.push((
                                    request,
                                    NetResourceKind::ExternalScript {
                                        order_id: Some(seq),
                                        script_nid: node,
                                        parser_inserted: true,
                                    },
                                ));
                            }
                            ferrum_js::vm::PendingWrittenScript::Inline { node, code } => {
                                prepended.push(PendingScript::Inline {
                                    nid: node,
                                    code,
                                    pre_parsed: None,
                                });
                            }
                        }
                    }
                    for item in prepended.into_iter().rev() {
                        self.ordered_scripts.push_front(item);
                    }
                }
            }
        }
        let at_barrier_boundary = match self.ordered_scripts.front() {
            None => true,
            Some(PendingScript::WaitForStyles(_)) => true,
            Some(PendingScript::Inline { nid, .. }) | Some(PendingScript::External { nid, .. }) => {
                self.static_parser_barriers.contains(nid)
            }
        };
        if self.pending_barrier_completion && at_barrier_boundary {
            self.pending_barrier_completion = false;
            self.parser_barriers_done += 1;
        }
        for (req, kind) in written_net {
            self.spawn_net_task(req, kind);
        }
        self.spawn_deferred_media_css();
        let Some(js) = &mut self.js else {
            return;
        };

        if ferrum_js::Interrupt::requested() {
            return;
        }
        if !self.pending_async_scripts.is_empty()
            && (self.ordered_scripts.is_empty()
                || self
                    .pending_async_scripts
                    .iter()
                    .any(|entry| !entry.parser_inserted))
        {
            // Keep the tick cadence while a deferred async script waits on
            // runnable work: checkpoint-deferred dynamic entries settle
            // through tick slices, and parser entries need one more pass
            // once the ordered queue drains. Entries parked behind a
            // non-empty ordered queue wait on a network resource (a
            // blocking style sheet or an undelivered blocking script)
            // whose completion message wakes the next pass — ticking
            // against a stalled fetch would busy-loop the renderer.
            self.deferred_tick_work = true;
        }
        if self.ordered_scripts.is_empty() {
            // Lifecycle transitions must observe the final script's settled
            // state: a bounded loading checkpoint can yield with its
            // Promise jobs pending, so give the next pass a chance to
            // drain them before declaring readiness.
            if js.has_drainable_microtask_checkpoint() {
                self.deferred_tick_work = true;
                return;
            }
            if !self.document_interactive {
                if let Some(af) = js.finish_main_autofocus(self.js_enabled) {
                    js.focused_node = Some(af);
                    js.focus_changed = true;
                    js.view.invalidate_interaction_styles();
                }
                self.document_interactive = true;
                js.set_ready_state("interactive");
                ran_any = true;
            }
            while let Some(&(seq, nid)) = self.defer_scripts.front() {
                if ferrum_js::Interrupt::requested() {
                    return;
                }
                if self.blocking_styles.iter().any(|&(_, id)| Self::blocks_scripts(js, id)) {
                    break;
                }
                // Same bounded-checkpoint gate as the ordered queue: a
                // deferred script must not start while Promise jobs of the
                // previous one are still pending.
                if js.has_drainable_microtask_checkpoint() {
                    self.deferred_tick_work = true;
                    break;
                }
                if js.module_is_deferred(nid) {
                    if ran_any && deadline.is_some_and(|d| std::time::Instant::now() >= d) {
                        self.deferred_tick_work = true;
                        break;
                    }
                    if !js.execute_deferred_module(nid) { break; }
                    if ferrum_js::Interrupt::requested() {
                        return;
                    }
                    self.defer_scripts.pop_front();
                    ran_any = true;
                    continue;
                }
                if !self.scripts_ready.contains_key(&seq) {
                    break;
                }
                if ran_any && deadline.is_some_and(|d| std::time::Instant::now() >= d) {
                    self.deferred_tick_work = true;
                    break;
                }
                let (seq, nid) = self.defer_scripts.pop_front().unwrap();
                let ready = self
                    .scripts_ready
                    .remove(&seq)
                    .unwrap_or(ReadyScript::Failed(None));
                Self::run_external_script(js, nid, ready, false);
                ran_any = true;
            }
        }

        loop {
            let mut progressed = false;
            let doc_keys: Vec<usize> = self.dynamic_ordered_scripts.keys().copied().collect();
            for doc_key in doc_keys {
                if ferrum_js::Interrupt::requested() {
                    return;
                }
                while let Some(&(seq, _)) = self
                    .dynamic_ordered_scripts
                    .get(&doc_key)
                    .and_then(VecDeque::front)
                {
                    if ferrum_js::Interrupt::requested() {
                        return;
                    }
                    if !self.scripts_ready.contains_key(&seq) {
                        break;
                    }
                    // Same bounded-checkpoint gate as the ordered and
                    // deferred queues: a dynamically ordered script must
                    // not start while the previous script's Promise jobs
                    // are still pending.
                    if js.has_drainable_microtask_checkpoint() {
                        self.deferred_tick_work = true;
                        return;
                    }
                    if ran_any && deadline.is_some_and(|d| std::time::Instant::now() >= d) {
                        self.deferred_tick_work = true;
                        break;
                    }
                    let (seq, nid) = self
                        .dynamic_ordered_scripts
                        .get_mut(&doc_key)
                        .unwrap()
                        .pop_front()
                        .unwrap();
                    let ready = self
                        .scripts_ready
                        .remove(&seq)
                        .unwrap_or(ReadyScript::Failed(None));
                    let parser_blocking = js.take_parser_blocking_script(nid);
                    Self::run_external_script(js, nid, ready, parser_blocking);
                    ran_any = true;
                    progressed = true;
                }
                if self
                    .dynamic_ordered_scripts
                    .get(&doc_key)
                    .is_some_and(VecDeque::is_empty)
                {
                    self.dynamic_ordered_scripts.remove(&doc_key);
                }
                if self.deferred_tick_work {
                    break;
                }
            }
            if !progressed || self.deferred_tick_work {
                break;
            }
        }

        if ferrum_js::Interrupt::requested() {
            return;
        }

        if js.pending_root_close.is_some()
            && self.ordered_scripts.is_empty()
            && self.defer_scripts.is_empty()
            && self.dynamic_ordered_scripts.is_empty()
            && self.pending_async_scripts.is_empty()
            && js.written_scripts.is_empty()
            && !js.modules_pending()
        {
            if js.has_drainable_microtask_checkpoint() {
                self.deferred_tick_work = true;
                return;
            }
            if js.finish_pending_root_close() {
                ran_any = true;
            }
        }

        if self.ordered_scripts.is_empty()
            && self.defer_scripts.is_empty()
            && js.written_scripts.is_empty()
            && !self.dom_load_events_fired
        {
            // The final deferred script's bounded checkpoint slice can
            // still leave its Promise jobs pending; deliver lifecycle
            // events only after they finish, on a later pass.
            if js.has_drainable_microtask_checkpoint() {
                self.deferred_tick_work = true;
                return;
            }
            self.dom_load_events_fired = true;
            Self::inject_extensions_for_run_at(
                js,
                &self.url,
                self.frames.context.is_some(),
                crate::extensions::RunAt::DocumentEnd,
            );
            js.navigation_event("domContentLoadedEventStart");
            let doc_root = js.doc.root();
            let _ = dispatch_dom_event(
                js,
                Some(doc_root),
                DomEventInit {
                    event_type: String::from("DOMContentLoaded"),
                    bubbles: true,
                    ..Default::default()
                },
            );
            js.navigation_event("domContentLoadedEventEnd");
            ran_any = true;
        }

        if self.dom_load_events_fired && !self.window_load_fired
            && self.pending_requests == 0
            && !js.has_pending_image_events()
            && self.image_queue.before_paint.is_empty()
            && !self.pending_link_events.iter().any(|(_, _, k)| k.is_none())
            && js.pending_scripts.is_empty()
            && js.written_scripts.is_empty()
            && self.pending_async_scripts.is_empty()
            && self.dynamic_ordered_scripts.is_empty() && !js.modules_pending()
            && js.frames.waiting == 0 && js.pending_frame_count == 0
            && !js.has_pending_iframe_nav()
        {
            // A DOMContentLoaded listener can enqueue a finite chain that
            // exceeds the loading slice, and the complete-state
            // readystatechange handler can do the same; announce complete
            // and deliver the window `load` event only in settled passes.
            if js.has_drainable_microtask_checkpoint() {
                self.deferred_tick_work = true;
                return;
            }
            if !self.complete_state_announced {
                self.complete_state_announced = true;
                js.set_ready_state("complete");
                if js.has_drainable_microtask_checkpoint() {
                    self.deferred_tick_work = true;
                    return;
                }
            }
            self.window_load_fired = true;
            Self::inject_extensions_for_run_at(
                js,
                &self.url,
                self.frames.context.is_some(),
                crate::extensions::RunAt::DocumentIdle,
            );
            // loadEventStart measures the load event itself, so it is
            // recorded immediately before dispatching it, after any
            // deferred checkpoint passes.
            js.navigation_event("loadEventStart");
            self.frames.with_children(js, |js| {
                let _ = dispatch_dom_event(
                    js,
                    None,
                    DomEventInit {
                        event_type: String::from("load"),
                        bubbles: false,
                        ..Default::default()
                    },
                );
            });
            js.navigation_event("loadEventEnd");
            self.frames.with_children(js, |js| {
                js.dispatch_page_transition_event("pageshow", false);
            });
            ran_any = true;
        }

        if ran_any {
            // Synchronize the actual keyboard target, including child frames,
            // rather than the host exposed by document.activeElement.
            let _ = self.sync_focus_from_js();
            self.video_only_nodes.clear();
            self.needs_style_and_layout = true;
            self.needs_repaint = true;
            self.bump_paint_epoch();
            // A freshly loaded document's `pageshow` listener may rename the
            // browsing context; capture it after the lifecycle handler so the
            // host field and the history record stay in sync with `window.name`.
            self.capture_window_name_from_js();
        }
    }

    pub fn max_scroll_y(&self) -> f32 {
        if let Some(height) = self.page_height() {
            (height * self.zoom - self.viewport_h).max(0.0)
        } else {
            0.0
        }
    }

    pub fn clamp_scroll(&mut self) {
        let max_y = self.max_scroll_y();
        self.scroll_y = self.scroll_y.clamp(0.0, max_y);
        let max_x = self.js.as_ref().map_or(0., |js|
            (js.view.content_size.0 * self.zoom - self.viewport_w).max(0.));
        self.scroll_x = self.scroll_x.clamp(0.0, max_x);
    }

    /// Returns `true` when `<body>` or `<html>` explicitly locks scrolling via `overflow: hidden`
    /// (e.g. while a modal dialog is open with `.EM1Mrb { overflow: hidden }`).
    fn root_scroll_locked(&self, horizontal: bool) -> bool {
        let Some(js) = &self.js else {
            return false;
        };
        ferrum_layout::layout::viewport_overflow_element(&js.doc,&self.styles)
            .and_then(|n|self.styles.get(&n))
            .is_some_and(|s|matches!(if horizontal { s.overflow_x } else { s.overflow_y },
                ferrum_css::style::Overflow::Hidden | ferrum_css::style::Overflow::Clip))
    }

    /// Route each wheel axis to the deepest scrollport that can move on it,
    /// dispatching a cancelable DOM `WheelEvent("wheel")` at the hit-tested target
    /// before performing native scrolling.
    pub fn scroll_at(
        &mut self,
        vp_rect: Rect,
        screen_x: f32,
        screen_y: f32,
        dx: f32,
        dy: f32,
    ) {
        self.scroll_at_with_modifiers(vp_rect, screen_x, screen_y, dx, dy, Modifiers::default());
    }

    pub fn scroll_at_with_modifiers(
        &mut self,
        vp_rect: Rect,
        screen_x: f32,
        screen_y: f32,
        dx: f32,
        dy: f32,
        mods: Modifiers,
    ) {
        if let Some(w) = &self.worker {
            return w.wheel(vp_rect, screen_x, screen_y, dx, dy, mods);
        }
        let _ = self.scroll_at_inner(vp_rect, screen_x, screen_y, dx, dy, mods, true);
    }

    pub fn set_smooth_wheel_enabled(&mut self, enabled: bool) {
        self.smooth_wheel_enabled = enabled;
        if !enabled {
            self.smooth_scroll.cancel();
        }
    }

    pub fn has_active_smooth_scroll(&self) -> bool {
        self.smooth_scroll.is_active()
    }

    fn settle_previewed_root(&mut self) {
        let Some(entry) = self.smooth_scroll.entries.iter()
            .find(|e| e.target.is_none() && e.rem_x == 0.) else { return; };
        let dy = entry.rem_y.round();
        self.smooth_scroll.cancel_target(None);
        self.scroll_by(0., dy);
    }

    /// Advances the 60 Hz smooth wheel animator by one integer-pixel vsync step
    /// per active scroll target without firing duplicate `WheelEvent`s or letting
    /// residual travel bleed across targets. Returns `true` if any target moved.
    pub fn advance_smooth_scroll(&mut self, now: std::time::Instant) -> bool {
        if self.reduced_motion || !self.smooth_wheel_enabled {
            self.smooth_scroll.cancel();
            return false;
        }
        let steps = self.smooth_scroll.advance_all(now);
        if steps.is_empty() {
            return false;
        }
        let mut any_moved = false;
        let z = self.zoom.max(0.1);
        for (target, _vp_rect, _x, _y, step_x, step_y) in steps {
            match target {
                Some(id) => {
                    let Some((max_x, max_y)) = self
                        .layout
                        .as_ref()
                        .and_then(|l| l.node_wheel_scroll_limits(id))
                    else {
                        self.smooth_scroll.cancel_target(Some(id));
                        continue;
                    };
                    let mut moved_id = false;
                    if step_x != 0.0 && max_x != 0.0 {
                        let cur = self.elem_scroll_x.get(&id).copied().unwrap_or(0.0);
                        let next = (cur + step_x / z).clamp(max_x.min(0.0), max_x.max(0.0));
                        if (next - cur).abs() > 0.01 {
                            if next != 0.0 {
                                self.elem_scroll_x.insert(id, next);
                            } else {
                                self.elem_scroll_x.remove(&id);
                            }
                            if let Some(js) = &mut self.js {
                                view::copy_scroll(&mut js.view.offsets_x, &self.elem_scroll_x, id);
                            }
                            moved_id = true;
                        }
                    }
                    if step_y != 0.0 && max_y != 0.0 {
                        let cur = self.elem_scroll_y.get(&id).copied().unwrap_or(0.0);
                        let next = (cur + step_y / z).clamp(max_y.min(0.0), max_y.max(0.0));
                        if (next - cur).abs() > 0.01 {
                            if next != 0.0 {
                                self.elem_scroll_y.insert(id, next);
                            } else {
                                self.elem_scroll_y.remove(&id);
                            }
                            if let Some(js) = &mut self.js {
                                view::copy_scroll(&mut js.view.offsets, &self.elem_scroll_y, id);
                            }
                            moved_id = true;
                        }
                    }
                    if moved_id {
                        any_moved = true;
                        self.pointer.defer_retest(std::time::Duration::from_millis(200));
                        self.wheel_retest_after =
                            Some(now + std::time::Duration::from_millis(120));
                        if let Some(js) = &mut self.js {
                            view::notify(js, Some(id));
                        }
                        self.video_only_nodes.clear();
                        self.needs_repaint = true;
                    } else {
                        self.smooth_scroll.cancel_target(Some(id));
                    }
                }
                None => {
                    let prev_scroll = (self.scroll_x, self.scroll_y);
                    self.scroll_by(step_x, step_y);
                    if (self.scroll_x, self.scroll_y) != prev_scroll {
                        any_moved = true;
                        self.wheel_retest_after =
                            Some(now + std::time::Duration::from_millis(120));
                    } else {
                        self.smooth_scroll.cancel_target(None);
                    }
                }
            }
        }
        any_moved
    }

    pub(super) fn scroll_at_without_wheel(
        &mut self,
        vp_rect: Rect,
        screen_x: f32,
        screen_y: f32,
        dx: f32,
        dy: f32,
    ) {
        self.smooth_scroll.cancel();
        let _ = self.scroll_at_inner(vp_rect, screen_x, screen_y, dx, dy, Modifiers::default(), false);
    }

    #[allow(clippy::too_many_arguments)]
    fn scroll_at_inner(
        &mut self,
        vp_rect: Rect,
        screen_x: f32,
        screen_y: f32,
        dx: f32,
        dy: f32,
        mods: Modifiers,
        dispatch_wheel: bool,
    ) -> ScrollOutcome {
        if dx == 0. && dy == 0. {
            return ScrollOutcome::Unhandled;
        }
        self.sync_select_popup();
        if self.select_popup.is_some() {
            if let Some(geom) = self.active_select_popup_geometry(vp_rect)
                && geom.popup_rect.contains(screen_x, screen_y)
            {
                let step = if dy > 0.0 { 1 } else if dy < 0.0 { -1 } else { 0 };
                if step != 0
                    && let Some(popup) = &mut self.select_popup
                    && popup.scroll_by_rows(step, geom.visible_count)
                {
                    self.bump_paint_epoch();
                    self.needs_repaint = true;
                }
                return ScrollOutcome::Prevented;
            }
            self.select_popup = None;
            self.bump_paint_epoch();
            self.needs_repaint = true;
        }
        if let Some((id, vp, x, y)) = self.frame_at(vp_rect, screen_x, screen_y) {
            if self.frames.is_visual_mirror(id) {
                match self.mirror_wheel(id, vp, x, y, dx, dy, mods, dispatch_wheel) {
                    ScrollOutcome::Prevented => return ScrollOutcome::Prevented,
                    ScrollOutcome::Moved => return ScrollOutcome::Moved,
                    ScrollOutcome::Unhandled => {
                        return self.scroll_at_local(vp_rect, screen_x, screen_y, dx, dy, mods, false);
                    }
                }
            }
            let (outcome, child_repaint) = self.in_frame(id, |child| {
                let outcome = child.scroll_at_inner(vp, x, y, dx, dy, mods, dispatch_wheel);
                (outcome, child.needs_repaint)
            });
            match outcome {
                ScrollOutcome::Prevented => {
                    if child_repaint {
                        self.needs_repaint = true;
                    }
                    return ScrollOutcome::Prevented;
                }
                ScrollOutcome::Moved => {
                    self.needs_repaint = true;
                    return ScrollOutcome::Moved;
                }
                ScrollOutcome::Unhandled => {
                    // Iframe did not cancel the wheel event and hit its scroll boundary:
                    // chain native scroll to the parent without firing a duplicate wheel event.
                    return self.scroll_at_local(vp_rect, screen_x, screen_y, dx, dy, mods, false);
                }
            }
        }
        self.scroll_at_local(vp_rect, screen_x, screen_y, dx, dy, mods, dispatch_wheel)
    }

    #[allow(clippy::too_many_arguments)]
    fn scroll_at_local(
        &mut self,
        vp_rect: Rect,
        screen_x: f32,
        screen_y: f32,
        dx: f32,
        dy: f32,
        mods: Modifiers,
        dispatch_wheel: bool,
    ) -> ScrollOutcome {
        let (mut dx, mut dy) = (dx, dy);
        let mut moved = false;
        let needs_wheel_dispatch = dispatch_wheel
            && self
                .js
                .as_mut()
                .is_some_and(JsRuntime::has_wheel_listener);
        let precomputed_targets = if needs_wheel_dispatch {
            let (hit, targets) = if let (Some(js), Some(layout)) = (&self.js, &self.layout) {
                let (hit, targets) = layout.wheel_hit_and_targets(
                    &js.doc,
                    &self.styles,
                    Some(&self.svg_sprites),
                    vp_rect,
                    (screen_x, screen_y),
                    (self.scroll_x, self.scroll_y),
                    self.zoom,
                    &ScrollAxes { x: &self.elem_scroll_x, y: &self.elem_scroll_y },
                    (dx, dy),
                );
                (hit, Some(targets))
            } else {
                (None, None)
            };
            if let Some(js) = &mut self.js {
                let zoom = self.zoom.max(0.1);
                let client_x = (screen_x - vp_rect.x) / zoom;
                let client_y = (screen_y - vp_rect.y) / zoom;
                let offset_x = hit.map(|(_, ox, _)| ox).unwrap_or(client_x);
                let offset_y = hit.map(|(_, _, oy)| oy).unwrap_or(client_y);
                let target = hit
                    .map(|(node, _, _)| node)
                    .or_else(|| js.doc.body())
                    .or_else(|| js.doc.document_element());
                if js.has_non_passive_wheel_listener(target) {
                    let cancelled = dispatch_dom_event(
                        js,
                        target,
                        DomEventInit {
                            event_type: String::from("wheel"),
                            client_x,
                            client_y,
                            offset_x,
                            offset_y,
                            buttons: self.mouse_buttons_mask,
                            ctrl_key: mods.ctrl,
                            shift_key: mods.shift,
                            alt_key: mods.alt,
                            delta_x: dx / zoom,
                            delta_y: dy / zoom,
                            delta_z: 0.0,
                            delta_mode: 0,
                            bubbles: true,
                            cancelable: true,
                            ..Default::default()
                        },
                    );
                    if cancelled {
                        self.smooth_scroll.cancel();
                        return ScrollOutcome::Prevented;
                    }
                } else {
                    // All wheel listeners on the hit path are passive (`preventDefault()`
                    // is a no-op): apply native scroll immediately and queue passive
                    // `wheel` delivery in arrival order (coalescing contiguous runs on
                    // the same `(mods, target)` without overwriting deferred batches).
                    if let Some(prev) = self
                        .pending_passive_wheel
                        .back_mut()
                        .filter(|p| p.mods == mods && p.target == target
                            && p.delta_x * dx >= 0. && p.delta_y * dy >= 0.)
                    {
                        prev.client_x = client_x;
                        prev.client_y = client_y;
                        prev.offset_x = offset_x;
                        prev.offset_y = offset_y;
                        prev.buttons = self.mouse_buttons_mask;
                        prev.delta_x += dx / zoom;
                        prev.delta_y += dy / zoom;
                    } else {
                        if self.pending_passive_wheel.len() >= 64 {
                            self.flush_pending_passive_wheel(Some(2.0));
                        }
                        if self.pending_passive_wheel.len() < 256 {
                            self.pending_passive_wheel.push_back(PendingPassiveWheel {
                                target,
                                client_x,
                                client_y,
                                offset_x,
                                offset_y,
                                buttons: self.mouse_buttons_mask,
                                mods,
                                delta_x: dx / zoom,
                                delta_y: dy / zoom,
                            });
                        }
                    }
                }
            }
            targets
        } else {
            None
        };
        let mut smooth_target: Option<NodeId> = None;
        let precomputed_targets = if dispatch_wheel
            && self.smooth_wheel_enabled
            && !self.reduced_motion
            && dx == 0.0
            && dy != 0.0
        {
            let resolved = precomputed_targets.or_else(|| {
                self.layout.as_ref().map(|layout| {
                    layout.wheel_targets(
                        vp_rect,
                        (screen_x, screen_y),
                        (self.scroll_x, self.scroll_y),
                        self.zoom,
                        &ScrollAxes {
                            x: &self.elem_scroll_x,
                            y: &self.elem_scroll_y,
                        },
                        (dx, dy),
                    )
                })
            });
            smooth_target = resolved.and_then(|t| t[1].map(|(id, _)| id));
            let (sx, sy) = self.smooth_scroll.add_for_target(
                vp_rect,
                screen_x,
                screen_y,
                smooth_target,
                dx,
                dy,
                std::time::Instant::now(),
            );
            dx = sx;
            dy = sy;
            None
        } else {
            precomputed_targets
        };
        if let Some(layout) = &self.layout {
            let targets = precomputed_targets.unwrap_or_else(|| {
                layout.wheel_targets(
                    vp_rect,
                    (screen_x, screen_y),
                    (self.scroll_x, self.scroll_y),
                    self.zoom,
                    &ScrollAxes { x: &self.elem_scroll_x, y: &self.elem_scroll_y },
                    (dx, dy),
                )
            });
            let mut changed = [None, None];
            for (axis, target) in targets.into_iter().enumerate() {
                let Some((id, next)) = target else { continue };
                let map = if axis == 0 {
                    dx = 0.;
                    &mut self.elem_scroll_x
                } else {
                    dy = 0.;
                    &mut self.elem_scroll_y
                };
                if (map.get(&id).copied().unwrap_or_default() - next).abs() <= 0.01 {
                    continue;
                }
                if next != 0. { map.insert(id, next); } else { map.remove(&id); }
                if let Some(js) = &mut self.js {
                    let dst = if axis == 0 { &mut js.view.offsets_x } else { &mut js.view.offsets };
                    view::copy_scroll(dst, map, id);
                }
                if changed[0] != Some(id) {
                    changed[axis] = Some(id);
                }
            }
            if changed.iter().any(Option::is_some) {
                moved = true;
                self.pointer.defer_retest(std::time::Duration::from_millis(200));
                self.wheel_retest_after =
                    Some(std::time::Instant::now() + std::time::Duration::from_millis(120));
                if let Some(js) = &mut self.js {
                    for id in changed.into_iter().flatten() {
                        view::notify(js, Some(id));
                    }
                }
                self.video_only_nodes.clear();
                self.needs_repaint = true;
            }
        }
        if dx != 0. || dy != 0. {
            let prev_scroll = (self.scroll_x, self.scroll_y);
            self.scroll_by(dx, dy);
            if (self.scroll_x, self.scroll_y) != prev_scroll {
                moved = true;
                self.wheel_retest_after =
                    Some(std::time::Instant::now() + std::time::Duration::from_millis(120));
            }
        }
        if moved {
            ScrollOutcome::Moved
        } else {
            if dispatch_wheel && self.smooth_wheel_enabled {
                self.smooth_scroll.cancel_target(smooth_target);
            }
            ScrollOutcome::Unhandled
        }
    }

    fn flush_pending_passive_wheel(&mut self, budget_ms: Option<f64>) {
        if self.pending_passive_wheel.is_empty() || self.js.is_none() {
            return;
        }
        let deadline = budget_ms.map(|ms| {
            std::time::Instant::now() + std::time::Duration::from_secs_f64((ms / 1000.0).max(0.0))
        });
        let mut dispatched = 0usize;
        while !self.pending_passive_wheel.is_empty() {
            if ferrum_js::Interrupt::requested()
                || self
                    .js
                    .as_ref()
                    .is_none_or(JsRuntime::has_pending_microtask_checkpoint)
            {
                break;
            }
            if dispatched > 0
                && (ferrum_js::Interrupt::yield_requested()
                    || deadline.is_some_and(|d| std::time::Instant::now() >= d))
            {
                break;
            }
            let Some(pw) = self.pending_passive_wheel.pop_front() else {
                break;
            };
            let Some(js) = &mut self.js else {
                break;
            };
            let init = DomEventInit {
                event_type: String::from("wheel"),
                client_x: pw.client_x,
                client_y: pw.client_y,
                offset_x: pw.offset_x,
                offset_y: pw.offset_y,
                buttons: pw.buttons,
                ctrl_key: pw.mods.ctrl,
                shift_key: pw.mods.shift,
                alt_key: pw.mods.alt,
                delta_x: pw.delta_x,
                delta_y: pw.delta_y,
                delta_z: 0.0,
                delta_mode: 0,
                bubbles: true,
                cancelable: true,
                ..Default::default()
            };
            if let Some(d) = deadline {
                let rem_ms = d
                    .saturating_duration_since(std::time::Instant::now())
                    .as_secs_f64()
                    * 1000.0;
                js.with_scroll_budget(rem_ms.max(0.25), |rt| {
                    let _ = dispatch_dom_event(rt, pw.target, init);
                });
            } else {
                let _ = dispatch_dom_event(js, pw.target, init);
            }
            dispatched += 1;
        }
    }

    pub(super) fn note_active_scroll_gesture(&mut self, delay: std::time::Duration) {
        let deadline = std::time::Instant::now() + delay;
        self.wheel_retest_after = Some(deadline);
        self.pointer.schedule_retest_after(deadline);
    }

    #[inline]
    fn is_scroll_hover_suppressed(&self, now: std::time::Instant) -> bool {
        self.smooth_scroll.is_active()
            || self.wheel_retest_after.is_some_and(|deadline| now < deadline)
    }

    fn cached_cursor_icon(&self) -> CursorIcon {
        let Some(top) = self.pointer.last.as_ref().and_then(|_| self.pointer.top_node()) else {
            return CursorIcon::Default;
        };
        if self.styles.get(&top).is_some_and(|s| s.cursor_pointer) {
            return CursorIcon::Pointer;
        }
        CursorIcon::Default
    }

    pub fn scroll_by(&mut self, dx: f32, dy: f32) {
        if let Some(w) = &self.worker {
            w.post(Command::ScrollBy(dx,dy));
            return;
        }
        let dx = if dx != 0. && self.root_scroll_locked(true) { 0. } else { dx };
        let dy = if dy != 0. && self.root_scroll_locked(false) { 0. } else { dy };
        if dx == 0. && dy == 0. { return; }
        let (old_x, old_y) = (self.scroll_x, self.scroll_y);
        self.scroll_x = (self.scroll_x + dx).max(0.0);
        let next_y = self.scroll_y + dy;
        self.scroll_y = if dy != 0.0 && (dy - dy.round()).abs() < 1e-3 {
            next_y.round()
        } else {
            next_y
        };
        self.clamp_scroll();
        if (self.scroll_y - old_y).abs() > 0.1 || (self.scroll_x - old_x).abs() > 0.1 {
            self.pointer.defer_retest(std::time::Duration::from_millis(200));
            self.video_only_nodes.clear();
            self.needs_repaint = true;
            if let Some(js) = &mut self.js {
                js.scroll_pos = (self.scroll_x / self.zoom, self.scroll_y / self.zoom);
                view::notify(js, None);
            }
        }
    }

    pub(super) fn scroll_to_fragment(&mut self, frag: &str) -> bool {
        self.smooth_scroll.cancel();
        let decoded = ferrum_net::url::percent_decode(frag);
        let frag = std::str::from_utf8(&decoded).unwrap_or(frag);
        if frag.is_empty() {
            self.scroll_y = 0.0;
            self.scroll_x = 0.0;
            self.needs_repaint = true;
            return true;
        }
        let target_node = self.doc().and_then(|doc| {
            doc.get_element_by_id(frag).or_else(|| {
                doc.descendants(doc.root()).into_iter().find(|&id| {
                    doc.as_element(id).and_then(|e| e.get_attr("name")) == Some(frag)
                })
            })
        });
        if let (Some(nid), Some(lt)) = (target_node, &self.layout)
            && let Some(r) = lt.node_bounds.get(&nid)
        {
            self.scroll_y = (r.y * self.zoom).max(0.0);
            self.clamp_scroll();
            self.needs_repaint = true;
            return true;
        }
        false
    }

    pub fn update_find_query(&mut self, query: &str) {
        if let Some(w) = &self.worker {
            let query=query.to_owned();
            w.post(Command::Find(query));
            return;
        }
        if let Some(lt) = &self.layout {
            self.search_matches = lt.find_text_matches(query);
            self.active_match = if self.search_matches.is_empty() {
                None
            } else {
                Some(0)
            };
            self.scroll_to_active_match();
            self.needs_repaint = true;
        }
    }

    pub fn step_find_match(&mut self, forward: bool) {
        if let Some(w) = &self.worker {
            w.post(Command::Step(forward));
            return;
        }
        let n = self.search_matches.len();
        if n == 0 {
            return;
        }
        let cur = self.active_match.unwrap_or(0);
        self.active_match = Some(if forward {
            (cur + 1) % n
        } else {
            (cur + n - 1) % n
        });
        self.scroll_to_active_match();
        self.needs_repaint = true;
    }

    fn scroll_to_active_match(&mut self) {
        let Some(m) = self.active_match.and_then(|i| self.search_matches.get(i)) else { return };
        self.smooth_scroll.cancel();
        let mut top = m.rect.y;
        for id in m.containers.iter().rev() {
            if let Some(js) = &mut self.js
                && let Some(rect) = js.node_bounds.get(id)
                && let Some(metrics) = js.view.boxes.get(id)
            {
                let max = (metrics.scroll_height - metrics.client_height).max(0.);
                let y = (top - rect.1 - metrics.client_height * 0.35).clamp(0., max);
                self.elem_scroll_y.insert(*id, y);
                js.view.offsets.insert(*id, y);
                top -= y;
            }
        }
        if !m.is_fixed {
            self.scroll_y = (top * self.zoom - self.viewport_h * 0.35).max(0.0);
            self.clamp_scroll();
        }
    }

    /// Returns `Some(dirty_px_rect)` in painter pixel coordinates when this tab's
    /// pending repaint is strictly limited to `<video>`/`<audio>` surface updates
    /// (empty rect when all dirty media elements are off-screen / zero-sized),
    /// or `None` when a full viewport repaint is required.
    pub(super) fn video_dirty_rect(&self, vp_rect: Rect) -> Option<Rect> {
        if self.video_only_nodes.is_empty()
            || self.needs_style_and_layout
            || self.hover_style_dirty
            || !self.frames.surfaces.is_empty()
            || !self.search_matches.is_empty()
            || !self.sel_rects.is_empty()
            || self.inspected_node.is_some()
        {
            return None;
        }
        if self.js.as_ref().is_some_and(|js| js.animation_changed()) {
            return None;
        }
        let layout = self.layout.as_ref()?;
        let scale = self.zoom.max(0.1);
        let sx = self.scroll_x / scale;
        let sy = self.scroll_y / scale;
        let mut union: Option<Rect> = None;
        for &nid in &self.video_only_nodes {
            let vr = layout.node_viewport_rect(nid, sx, sy, Some(&ScrollAxes { x: &self.elem_scroll_x, y: &self.elem_scroll_y }))?;
            if vr.width <= 0.0 || vr.height <= 0.0 {
                continue;
            }
            let x0 = (vp_rect.x + vr.x * scale).floor();
            let y0 = (vp_rect.y + vr.y * scale).floor();
            let x1 = (vp_rect.x + (vr.x + vr.width) * scale).ceil();
            let y1 = (vp_rect.y + (vr.y + vr.height) * scale).ceil();
            let px_rect = Rect {
                x: x0,
                y: y0,
                width: (x1 - x0).max(0.0),
                height: (y1 - y0).max(0.0),
            };
            union = Some(match union {
                None => px_rect,
                Some(acc) => {
                    let ux0 = acc.x.min(px_rect.x);
                    let uy0 = acc.y.min(px_rect.y);
                    let ux1 = (acc.x + acc.width).max(px_rect.x + px_rect.width);
                    let uy1 = (acc.y + acc.height).max(px_rect.y + px_rect.height);
                    Rect {
                        x: ux0,
                        y: uy0,
                        width: (ux1 - ux0).max(0.0),
                        height: (uy1 - uy0).max(0.0),
                    }
                }
            });
        }
        Some(union.unwrap_or_default())
    }

    pub fn paint(
        &mut self,
        painter: &mut Painter,
        fonts: &mut FontSystem,
        vp_rect: Rect,
        caret_visible: bool,
    ) {
        let _ = self.paint_ex(painter, fonts, vp_rect, caret_visible, None);
    }

    /// Paints the tab, optionally clipping to `dirty_rect` (painter pixel coordinates).
    /// Performs retained vertical scroll-blit (`Painter::scroll_rect_y` + repainting only
    /// the newly exposed strip and `position: fixed`/`sticky` overlay rects) when rendering
    /// a pure vertical scroll delta into a clean retained framebuffer.
    /// Returns `true` if a clipped partial repaint (`dirty_rect`) was actually performed.
    pub(super) fn paint_ex(
        &mut self,
        painter: &mut Painter,
        fonts: &mut FontSystem,
        vp_rect: Rect,
        caret_visible: bool,
        dirty_rect: Option<Rect>,
    ) -> bool {
        if let Some(worker) = &self.worker {
            self.viewport_w = vp_rect.width;
            self.viewport_h = vp_rect.height;
            worker.paint(
                painter,
                fonts,
                vp_rect,
                caret_visible,
                self.dark_mode,
                self.reduced_motion,
                self.language,
            );
            return false;
        }
        self.video_only_nodes.clear();
        self.last_paint_damage = TabPaintDamage {
            incremental: false,
            scroll_shift: None,
            dirty_spans: vec![(0, vp_rect.height.round().max(0.0) as u32)],
        };
        self.harvest_js_telemetry();
        let prev_layout_ptr = self.layout.as_ref().map(|l| Rc::as_ptr(l) as usize);
        self.set_viewport(vp_rect.width, vp_rect.height, self.dark_mode);
        self.ensure_layout(fonts);
        self.render_frames(fonts, caret_visible);
        let paint_t0 = std::time::Instant::now();
        let (did_partial, blit_hit, dirty_pct) = self.paint_after_layout(
            painter,
            fonts,
            vp_rect,
            caret_visible,
            dirty_rect,
            prev_layout_ptr,
        );
        let paint_us = paint_t0.elapsed().as_micros().min(u32::MAX as u128) as u32;
        self.note_page_paint();
        self.telemetry.paint_us = paint_us;
        self.telemetry.cum_paint_us = self
            .telemetry
            .cum_paint_us
            .wrapping_add(u64::from(paint_us));
        self.telemetry.scroll_blit_hit = blit_hit;
        self.telemetry.dirty_pixels_pct = dirty_pct;
        self.telemetry.paint_passes = self.telemetry.paint_passes.saturating_add(1);
        if prev_layout_ptr.is_some()
            && prev_layout_ptr == self.layout.as_ref().map(|l| Rc::as_ptr(l) as usize)
        {
            self.telemetry.scroll_blit_attempts =
                self.telemetry.scroll_blit_attempts.saturating_add(1);
            if blit_hit {
                self.telemetry.scroll_blit_hits_window =
                    self.telemetry.scroll_blit_hits_window.saturating_add(1);
            }
        }
        if paint_us >= ferrum_js::SLOW_FRAME_THRESHOLD_US
            && let Some(js) = &mut self.js
        {
            js.record_external_long_task(
                ferrum_js::PerfStage::Paint,
                paint_us,
                format!("Paint ({dirty_pct}% dirty)"),
            );
        }
        self.telemetry_seq = self.telemetry_seq.wrapping_add(1);
        did_partial
    }

    fn paint_after_layout(
        &mut self,
        painter: &mut Painter,
        fonts: &mut FontSystem,
        vp_rect: Rect,
        caret_visible: bool,
        dirty_rect: Option<Rect>,
        prev_layout_ptr: Option<usize>,
    ) -> (bool, bool, u8) {
        self.sync_select_popup();

        // Synchronize GPU NV12 video overlay surfaces so only a single eligible visible
        // `<video>` punches a transparent hole while non-eligible videos paint CPU RGBA.
        let promoted = self.resolve_gpu_video_overlay(vp_rect).map(|(id, _)| id);
        let overlay_toggled = if let Some(js) = &mut self.js {
            js.sync_video_overlay_surfaces(promoted) || self.promoted_video_node != promoted
        } else {
            self.promoted_video_node.is_some()
        };
        self.promoted_video_node = promoted;
        if overlay_toggled {
            self.bump_paint_epoch();
        }

        let cur_layout_ptr = self.layout.as_ref().map(|l| Rc::as_ptr(l) as usize);
        let effective_dirty = if prev_layout_ptr.is_some()
            && prev_layout_ptr == cur_layout_ptr
            && self.frames.surfaces.is_empty()
            && !overlay_toggled
        {
            dirty_rect
        } else {
            None
        };

        let buf_ptr = painter.pixels.as_ptr() as usize;
        let styles_ptr = Rc::as_ptr(&self.styles) as usize;
        let focused_hash = self.focused_control_hash();
        // Caret blink phase only affects visual output when a page control is focused.
        let eff_caret = caret_visible && self.interaction.focused.is_some();

        if let (Some(js), Some(layout)) = (&mut self.js, &self.layout) {
            let content_editable_caret = if eff_caret {
                ferrum_js::content_editable::focused_caret_rect(js, layout, self.zoom)
            } else {
                None
            };
            let doc_dirty_gen = js.doc.visual_generation;
            let canvas_gen = js.doc.canvas_generation;
            let offsets = ScrollAxes { x: &self.elem_scroll_x, y: &self.elem_scroll_y };
            let images_len = self.images.len();
            let fullscreen_len = js.doc.fullscreen.len();
            let scale = self.zoom.max(0.1);

            let vp_x = vp_rect.x.round() as i32;
            let vp_y = vp_rect.y.round() as i32;
            let vp_w = vp_rect.width.round() as i32;
            let vp_h = vp_rect.height.round() as i32;
            let exact_vp = vp_x >= 0
                && vp_y >= 0
                && vp_w > 0
                && vp_h > 0
                && vp_x + vp_w <= painter.width as i32
                && vp_y + vp_h <= painter.height as i32
                && (vp_rect.x - vp_x as f32).abs() < 1e-3
                && (vp_rect.y - vp_y as f32).abs() < 1e-3
                && (vp_rect.width - vp_w as f32).abs() < 1e-3
                && (vp_rect.height - vp_h as f32).abs() < 1e-3;

            let frames_offscreen_at = |sy_css: f32| -> bool {
                self.frames.surfaces.is_empty()
                    || self.frames.surfaces.keys().all(|&fid| {
                        layout
                            .node_viewport_rect(fid, self.scroll_x / scale, sy_css, Some(&offsets))
                            .is_some_and(|r| {
                                r.width <= 0.0
                                    || r.height <= 0.0
                                    || r.right() <= 0.0
                                    || r.bottom() <= 0.0
                                    || r.x >= layout.viewport_width
                                    || r.y >= layout.viewport_height
                            })
                    })
            };
            let frames_offscreen_now = frames_offscreen_at(self.scroll_y / scale);
            let scroll_blit_eligible = effective_dirty.is_none()
                && exact_vp
                && prev_layout_ptr.is_some()
                && prev_layout_ptr == cur_layout_ptr
                && !self.has_fixed_bg
                && frames_offscreen_now
                && self.search_matches.is_empty()
                && self.sel_rects.is_empty()
                && self.inspected_node.is_none()
                && self.select_popup.is_none()
                && !self
                    .interaction
                    .focused
                    .is_some_and(|f| ferrum_js::content_editable::is_editing_host(js, f));
            let slot = if scroll_blit_eligible {
                self.retained_scroll_bufs.iter().position(|e| {
                    e.buf_ptr == buf_ptr
                        && e.painter_w == painter.width
                        && e.painter_h == painter.height
                        && (e.vp_x, e.vp_y, e.vp_w, e.vp_h) == (vp_x, vp_y, vp_w, vp_h)
                        && e.nav_gen == self.nav_generation
                        && e.layout_ptr == cur_layout_ptr.unwrap()
                        && e.styles_ptr == styles_ptr
                        && e.paint_epoch == self.paint_epoch
                        && e.doc_dirty_gen == doc_dirty_gen
                        && e.canvas_gen == canvas_gen
                        && e.images_len == images_len
                        && e.fullscreen_len == fullscreen_len
                        && e.focused_hash == focused_hash
                        && e.active == self.interaction.active
                        && e.zoom_bits == self.zoom.to_bits()
                        && e.dark_mode == self.dark_mode
                        && e.caret_visible == eff_caret
                        && e.scroll_x_bits == self.scroll_x.to_bits()
                })
            } else {
                None
            };
            if let Some(slot_idx) = slot {
                let old_scroll_y = self.retained_scroll_bufs[slot_idx].scroll_y;
                let old_anim_rects =
                    std::mem::take(&mut self.retained_scroll_bufs[slot_idx].pending_old_rects);
                let mut hover_dirty_nodes =
                    std::mem::take(&mut self.retained_scroll_bufs[slot_idx].pending_damage_nodes);
                if self.progress_animation_active {
                    // An indeterminate `<progress>` changes pixels every frame
                    // without a style/layout/dirty-generation change. Treat
                    // every painted visible one as localized damage so a
                    // retained scroll blit repaints its sweep at the new
                    // animation time and scroll position instead of shifting
                    // a frozen frame.
                    for node in &js.doc.nodes {
                        let is_indeterminate = match &node.kind {
                            ferrum_html::NodeKind::Element(el) => {
                                el.tag_name == "progress" && el.get_attr("value").is_none()
                            }
                            _ => false,
                        };
                        if !is_indeterminate
                            || !layout.node_bounds.contains_key(&node.id)
                            || !self.styles.get(&node.id).is_some_and(
                                ferrum_layout::indeterminate_progress_paints_animation,
                            )
                        {
                            continue;
                        }
                        if !hover_dirty_nodes.contains(&node.id) {
                            hover_dirty_nodes.push(node.id);
                        }
                    }
                }
                let raw_dy = self.scroll_y - old_scroll_y;
                let cur_elem = elem_scroll_snapshot(&self.elem_scroll_x, &self.elem_scroll_y);
                let elem_changed = cur_elem != self.retained_scroll_bufs[slot_idx].elem_scroll;
                let dy = raw_dy.round() as i32;
                let max_shift = (vp_h - 16).max(1);
                // A GPU-promoted video punches a transparent hole into the CPU frame;
                // the retained scroll blit is safe only while that hole translates by
                // exactly the same device-pixel delta as the rest of the page.
                let video_matches_scroll = self.promoted_video_node.is_none_or(|nid| {
                    let sx = self.scroll_x / scale;
                    let (Some(old_vr), Some(new_vr)) = (
                        layout.node_viewport_rect(nid, sx, old_scroll_y / scale, Some(&offsets)),
                        layout.node_viewport_rect(nid, sx, self.scroll_y / scale, Some(&offsets)),
                    ) else {
                        return false;
                    };
                    (old_vr.x - new_vr.x).abs() < 0.01
                        && (old_vr.width - new_vr.width).abs() < 0.01
                        && (old_vr.height - new_vr.height).abs() < 0.01
                        && ((old_vr.y - new_vr.y) * scale - dy as f32).abs() <= 1.5
                });
                let push_clamped =
                    |list: &mut Vec<Rect>, x0: f32, y0: f32, x1: f32, y1: f32| {
                        let cx0 = x0.floor().max(vp_rect.x);
                        let cy0 = y0.floor().max(vp_rect.y);
                        let cx1 = x1.ceil().min(vp_rect.right());
                        let cy1 = y1.ceil().min(vp_rect.bottom());
                        if cx1 > cx0 && cy1 > cy0 {
                            list.push(Rect {
                                x: cx0,
                                y: cy0,
                                width: cx1 - cx0,
                                height: cy1 - cy0,
                            });
                        }
                    };
                let vp_area = (vp_w as u64) * (vp_h as u64);

                if dy == 0
                    && (!hover_dirty_nodes.is_empty() || !old_anim_rects.is_empty())
                    && raw_dy.abs() < 1e-3
                    && !elem_changed
                {
                    // Localized pure-hover / localized paint-only animation clipped repaint
                    // without disturbing `retained_scroll_bufs`.
                    let mut dirty_rects: Vec<Rect> =
                        Vec::with_capacity(hover_dirty_nodes.len() + old_anim_rects.len());
                    let mut all_resolved = true;
                    let sx = self.scroll_x / scale;
                    let sy = self.scroll_y / scale;
                    for &or in &old_anim_rects {
                        if or.width > 0.0 && or.height > 0.0 {
                            push_clamped(
                                &mut dirty_rects,
                                vp_rect.x + or.x * scale - 6.0,
                                vp_rect.y + or.y * scale - 6.0,
                                vp_rect.x + or.right() * scale + 6.0,
                                vp_rect.y + or.bottom() * scale + 6.0,
                            );
                        }
                    }
                    for &nid in &hover_dirty_nodes {
                        let outset = self
                            .styles
                            .get(&nid)
                            .map_or([6.0; 4], style_ink_outset);
                        if let Some(vr) =
                            layout.node_viewport_rect_with_outset(nid, sx, sy, Some(&offsets), outset)
                        {
                            if vr.width > 0.0 && vr.height > 0.0 {
                                push_clamped(
                                    &mut dirty_rects,
                                    vp_rect.x + vr.x * scale - 2.0,
                                    vp_rect.y + vr.y * scale - 2.0,
                                    vp_rect.x + vr.right() * scale + 2.0,
                                    vp_rect.y + vr.bottom() * scale + 2.0,
                                );
                            }
                        } else {
                            all_resolved = false;
                            break;
                        }
                    }
                    if all_resolved {
                        let merged = merge_dirty_rects(dirty_rects);
                        let dirty_area: u64 = merged
                            .iter()
                            .map(|r| (r.width.ceil() as u64) * (r.height.ceil() as u64))
                            .sum();
                        if dirty_area * 4 <= vp_area * 3 {
                            let dirty_spans = rects_to_viewport_row_spans(&merged, vp_y, vp_h);
                            let animation_time_ms = js.now_ms();
self.last_paint_animation_time_ms = animation_time_ms;
                            paint_webpage_rects_fast(
                                Some(&self.svg_sprites),
                                painter,
                                &mut js.fonts,
                                PaintWebpageParams {
                                    doc: &js.doc,
                                    layout,
                                    styles: &self.styles,
                                    images: &self.images,
                                    svg_cache: &mut self.svg_cache,
                                    frame_surfaces: Some(&self.frames.surfaces),
                                    viewport_rect: vp_rect,
                                    scroll_x: self.scroll_x,
                                    scroll_y: self.scroll_y,
                                    zoom: self.zoom,
                                    animation_time_ms,
                                    focused_node: self.interaction.focused,
                                    caret_visible: eff_caret,
                                    caret_rect: content_editable_caret,
                                    search_matches: &self.search_matches,
                                    active_match_idx: self.active_match,
                                    selection_rects: &self.sel_rects,
                                    inspected_node: self.inspected_node,
                                    elem_scroll_y: Some(&offsets),
                                },
                                &merged,
                            );
                            record_svg_fingerprints(
                                &js.doc,
                                &self.styles,
                                &self.svg_cache,
                                &mut self.svg_cache_fingerprints,
                            );
                            js.record_paint();
                            self.scroll_blit_hits += 1;
                            self.last_paint_damage = TabPaintDamage {
                                incremental: true,
                                scroll_shift: None,
                                dirty_spans,
                            };
                            let pct = ((dirty_area * 100) / vp_area.max(1)).min(100) as u8;
                            return (false, true, pct);
                        }
                    }
                } else if dy == 0 && raw_dy.abs() < 1e-3 && elem_changed {
                    // Inner (overflow:auto/scroll) container scrolled without moving
                    // the document: use `painter.scroll_rect_y` inside the scrollport
                    // when eligible for a pure vertical inner scroll, or fall back to
                    // clipped scrollport repaint (no full-page repaint and no reflow).
                    let sx = self.scroll_x / scale;
                    let sy = self.scroll_y / scale;
                    let mut dirty_rects: Vec<Rect> = Vec::new();
                    let mut all_resolved = true;
                    let mut changed_ids: Vec<NodeId> = Vec::new();
                    let previous = &self.retained_scroll_bufs[slot_idx].elem_scroll;
                    for &(id, x, y) in &cur_elem {
                        let old = previous.binary_search_by_key(&id.0, |v| v.0.0).ok();
                        if old.is_none_or(|i| (previous[i].1, previous[i].2) != (x, y)) {
                            changed_ids.push(id);
                        }
                    }
                    for &(id, _, _) in previous {
                        if cur_elem.binary_search_by_key(&id.0, |v| v.0.0).is_err() {
                            changed_ids.push(id);
                        }
                    }
                    let mut inner_blit_done = false;
                    let mut inner_blit_pct = 0u8;
                    if changed_ids.len() == 1
                        && let Some(new_plan) = layout.scroll_blit_fixed_plan(sx, sy, Some(&offsets))
                    {
                        let id = changed_ids[0];
                        let (old_x, old_y) = previous
                            .binary_search_by_key(&id.0, |v| v.0.0)
                            .ok()
                            .map(|i| (previous[i].1, previous[i].2))
                            .unwrap_or((0.0, 0.0));
                        let (new_x, new_y) = cur_elem
                            .binary_search_by_key(&id.0, |v| v.0.0)
                            .ok()
                            .map(|i| (cur_elem[i].1, cur_elem[i].2))
                            .unwrap_or((0.0, 0.0));
                        let raw_inner_dx = new_x - old_x;
                        let raw_inner_dy_px = (new_y - old_y) * scale;
                        let inner_dy = raw_inner_dy_px.round() as i32;
                        if raw_inner_dx.abs() < 1e-3
                            && inner_dy != 0
                            && (raw_inner_dy_px - inner_dy as f32).abs() < 1e-3
                            && let Some(spec) =
                                layout.inner_scroll_blit_spec(id, sx, sy, Some(&offsets))
                        {
                            let fx0 = vp_rect.x + spec.port_rect.x * scale;
                            let fy0 = vp_rect.y + spec.port_rect.y * scale;
                            let fx1 = vp_rect.x + spec.port_rect.right() * scale;
                            let fy1 = vp_rect.y + spec.port_rect.bottom() * scale;
                            let px0 = fx0.ceil().max(vp_rect.x) as i32;
                            let py0 = fy0.ceil().max(vp_rect.y) as i32;
                            let px1 = fx1.floor().min(vp_rect.right()) as i32;
                            let py1 = fy1.floor().min(vp_rect.bottom()) as i32;
                            let top_r = (spec.top_radius * scale).ceil() as i32;
                            let bot_r = (spec.bottom_radius * scale).ceil() as i32;
                            let sy0 = py0 + top_r;
                            let mut sy1 = py1 - bot_r;
                            let mut sx1 = px1;
                            // Exclude overlay scrollbar strips from `scroll_rect_y` so
                            // shifting never drags the translucent thumb across content,
                            // and repaint the narrow scrollbar strips at the new offset.
                            let vbar_strip = if spec.has_vertical_scrollbar {
                                let vbar_x =
                                    (vp_rect.x + spec.unclipped_right * scale - 11.0).floor() as i32;
                                if vbar_x < sx1 {
                                    sx1 = vbar_x.max(px0);
                                    true
                                } else {
                                    false
                                }
                            } else {
                                false
                            };
                            let hbar_strip = if spec.has_horizontal_scrollbar {
                                let hbar_y =
                                    (vp_rect.y + spec.unclipped_bottom * scale - 11.0).floor() as i32;
                                if hbar_y < sy1 {
                                    sy1 = hbar_y.max(sy0);
                                    true
                                } else {
                                    false
                                }
                            } else {
                                false
                            };
                            let sw = sx1 - px0;
                            let sh = sy1 - sy0;
                            if sw >= 16
                                && sh >= 16
                                && inner_dy.abs() <= (sh * 3) / 4
                                && px0 >= vp_x
                                && sx1 <= vp_x + vp_w
                                && sy0 >= vp_y
                                && sy1 <= vp_y + vp_h
                            {
                                let mut inner_dirty: Vec<Rect> = Vec::new();
                                let push_in = |list: &mut Vec<Rect>,
                                               x0: f32,
                                               y0: f32,
                                               x1: f32,
                                               y1: f32,
                                               bx0: f32,
                                               by0: f32,
                                               bx1: f32,
                                               by1: f32| {
                                    let cx0 = x0.floor().max(bx0);
                                    let cy0 = y0.floor().max(by0);
                                    let cx1 = x1.ceil().min(bx1);
                                    let cy1 = y1.ceil().min(by1);
                                    if cx1 > cx0 && cy1 > cy0 {
                                        list.push(Rect {
                                            x: cx0,
                                            y: cy0,
                                            width: cx1 - cx0,
                                            height: cy1 - cy0,
                                        });
                                    }
                                };
                                // 1. Newly exposed strip inside the shifted scrollport interior.
                                if inner_dy > 0 {
                                    push_in(
                                        &mut inner_dirty,
                                        px0 as f32,
                                        sy1 as f32 - inner_dy as f32 - 2.0,
                                        sx1 as f32,
                                        sy1 as f32,
                                        px0 as f32,
                                        sy0 as f32,
                                        sx1 as f32,
                                        sy1 as f32,
                                    );
                                } else {
                                    push_in(
                                        &mut inner_dirty,
                                        px0 as f32,
                                        sy0 as f32,
                                        sx1 as f32,
                                        sy0 as f32 + (-inner_dy) as f32 + 2.0,
                                        px0 as f32,
                                        sy0 as f32,
                                        sx1 as f32,
                                        sy1 as f32,
                                    );
                                }
                                // 2. Overlay scrollbar strips excluded from `scroll_rect_y`.
                                if vbar_strip {
                                    push_clamped(
                                        &mut inner_dirty,
                                        sx1 as f32 - 1.0,
                                        fy0 - 2.0,
                                        fx1 + 2.0,
                                        fy1 + 2.0,
                                    );
                                }
                                if hbar_strip {
                                    push_clamped(
                                        &mut inner_dirty,
                                        fx0 - 2.0,
                                        sy1 as f32 - 1.0,
                                        fx1 + 2.0,
                                        fy1 + 2.0,
                                    );
                                }
                                // 3. Rounded corner bands and any fractional edge seams.
                                if top_r > 0 || (fy0 - py0 as f32).abs() > 1e-3 {
                                    push_clamped(
                                        &mut inner_dirty,
                                        fx0 - 2.0,
                                        fy0 - 2.0,
                                        fx1 + 2.0,
                                        sy0 as f32 + 2.0,
                                    );
                                }
                                if bot_r > 0 || (fy1 - py1 as f32).abs() > 1e-3 {
                                    push_clamped(
                                        &mut inner_dirty,
                                        fx0 - 2.0,
                                        (py1 - bot_r) as f32 - 2.0,
                                        fx1 + 2.0,
                                        fy1 + 2.0,
                                    );
                                }
                                if (fx0 - px0 as f32).abs() > 1e-3 {
                                    push_clamped(
                                        &mut inner_dirty,
                                        fx0 - 2.0,
                                        fy0 - 2.0,
                                        px0 as f32 + 2.0,
                                        fy1 + 2.0,
                                    );
                                }
                                if !vbar_strip && (fx1 - px1 as f32).abs() > 1e-3 {
                                    push_clamped(
                                        &mut inner_dirty,
                                        px1 as f32 - 2.0,
                                        fy0 - 2.0,
                                        fx1 + 2.0,
                                        fy1 + 2.0,
                                    );
                                }
                                // 4. Fixed/sticky overlays intersecting the inner scrollport.
                                for old_r in &self.retained_scroll_bufs[slot_idx].fixed_sticky_rects
                                {
                                    push_in(
                                        &mut inner_dirty,
                                        vp_rect.x + old_r.x * scale - 2.0,
                                        vp_rect.y + old_r.y * scale - inner_dy as f32 - 2.0,
                                        vp_rect.x + old_r.right() * scale + 2.0,
                                        vp_rect.y + old_r.bottom() * scale - inner_dy as f32 + 2.0,
                                        px0 as f32,
                                        sy0 as f32,
                                        sx1 as f32,
                                        sy1 as f32,
                                    );
                                }
                                for new_r in &new_plan.overlay_rects {
                                    push_in(
                                        &mut inner_dirty,
                                        vp_rect.x + new_r.x * scale - 2.0,
                                        vp_rect.y + new_r.y * scale - 2.0,
                                        vp_rect.x + new_r.right() * scale + 2.0,
                                        vp_rect.y + new_r.bottom() * scale + 2.0,
                                        px0 as f32,
                                        py0 as f32,
                                        px1 as f32,
                                        py1 as f32,
                                    );
                                }
                                // 4. Localized damage nodes and prior animated transform rects.
                                for &or in &old_anim_rects {
                                    if or.width > 0.0 && or.height > 0.0 {
                                        let ox0 = vp_rect.x + or.x * scale - 6.0;
                                        let oy0 = vp_rect.y + or.y * scale - 6.0;
                                        let ox1 = vp_rect.x + or.right() * scale + 6.0;
                                        let oy1 = vp_rect.y + or.bottom() * scale + 6.0;
                                        push_in(
                                            &mut inner_dirty,
                                            ox0,
                                            oy0 - inner_dy as f32,
                                            ox1,
                                            oy1 - inner_dy as f32,
                                            px0 as f32,
                                            sy0 as f32,
                                            sx1 as f32,
                                            sy1 as f32,
                                        );
                                        push_clamped(&mut inner_dirty, ox0, oy0, ox1, oy1);
                                    }
                                }
                                let mut inner_hover_ok = true;
                                for &nid in &hover_dirty_nodes {
                                    let outset = self
                                        .styles
                                        .get(&nid)
                                        .map_or([6.0; 4], style_ink_outset);
                                    match layout.node_viewport_rect_with_outset(
                                        nid,
                                        sx,
                                        sy,
                                        Some(&offsets),
                                        outset,
                                    ) {
                                        Some(vr) if vr.width > 0.0 && vr.height > 0.0 => {
                                            push_clamped(
                                                &mut inner_dirty,
                                                vp_rect.x + vr.x * scale - 2.0,
                                                vp_rect.y + vr.y * scale - 2.0,
                                                vp_rect.x + vr.right() * scale + 2.0,
                                                vp_rect.y + vr.bottom() * scale + 2.0,
                                            );
                                        }
                                        Some(_) => {}
                                        None => {
                                            inner_hover_ok = false;
                                            break;
                                        }
                                    }
                                }
                                if inner_hover_ok {
                                    let merged = merge_dirty_rects(inner_dirty);
                                    let port_area = ((px1 - px0) as u64) * ((py1 - py0) as u64);
                                    let dirty_area: u64 = merged
                                        .iter()
                                        .map(|r| (r.width.ceil() as u64) * (r.height.ceil() as u64))
                                        .sum();
                                    if !merged.is_empty() && dirty_area * 4 <= port_area * 3 {
                                        let dirty_spans =
                                            rects_to_viewport_row_spans(&merged, vp_y, vp_h);
                                        painter.scroll_rect_y(
                                            px0 as usize,
                                            sy0 as usize,
                                            sw as usize,
                                            sh as usize,
                                            inner_dy as isize,
                                        );
                                        let animation_time_ms = js.now_ms();
self.last_paint_animation_time_ms = animation_time_ms;
                                        paint_webpage_rects_fast(
                                            Some(&self.svg_sprites),
                                            painter,
                                            &mut js.fonts,
                                            PaintWebpageParams {
                                                doc: &js.doc,
                                                layout,
                                                styles: &self.styles,
                                                images: &self.images,
                                                svg_cache: &mut self.svg_cache,
                                                frame_surfaces: Some(&self.frames.surfaces),
                                                viewport_rect: vp_rect,
                                                scroll_x: self.scroll_x,
                                                scroll_y: self.scroll_y,
                                                zoom: self.zoom,
                                                animation_time_ms,
                                                focused_node: self.interaction.focused,
                                                caret_visible: eff_caret,
                                                caret_rect: content_editable_caret,
                                                search_matches: &self.search_matches,
                                                active_match_idx: self.active_match,
                                                selection_rects: &self.sel_rects,
                                                inspected_node: self.inspected_node,
                                                elem_scroll_y: Some(&offsets),
                                            },
                                            &merged,
                                        );
                                        self.retained_scroll_bufs[slot_idx].elem_scroll =
                                            cur_elem.clone();
                                        self.retained_scroll_bufs[slot_idx].scroll_subrect =
                                            new_plan.scroll_subrect;
                                        self.retained_scroll_bufs[slot_idx].fixed_sticky_rects =
                                            new_plan.overlay_rects;
                                        record_svg_fingerprints(
                                            &js.doc,
                                            &self.styles,
                                            &self.svg_cache,
                                            &mut self.svg_cache_fingerprints,
                                        );
                                        js.record_paint();
                                        self.scroll_blit_hits += 1;
                                        self.last_paint_damage = TabPaintDamage {
                                            incremental: true,
                                            scroll_shift: Some(ferrum_platform::GpuScrollShift {
                                                rect: ferrum_platform::PixelBox {
                                                    x: (px0 - vp_x).max(0) as u32,
                                                    y: (sy0 - vp_y).max(0) as u32,
                                                    width: sw.max(0) as u32,
                                                    height: sh.max(0) as u32,
                                                },
                                                dy: inner_dy,
                                            }),
                                            dirty_spans,
                                        };
                                        inner_blit_pct =
                                            ((dirty_area * 100) / vp_area.max(1)).min(100) as u8;
                                        inner_blit_done = true;
                                    }
                                }
                            }
                        }
                    }
                    if inner_blit_done {
                        return (false, true, inner_blit_pct);
                    }
                    for &id in &changed_ids {
                        match layout.scrollport_viewport_rect(id, sx, sy, Some(&offsets)) {
                            Some(r) if r.width > 0.0 && r.height > 0.0 => push_clamped(
                                &mut dirty_rects,
                                vp_rect.x + r.x * scale,
                                vp_rect.y + r.y * scale,
                                vp_rect.x + r.right() * scale,
                                vp_rect.y + r.bottom() * scale,
                            ),
                            Some(_) => {}
                            None => {
                                all_resolved = false;
                                break;
                            }
                        }
                    }
                    if all_resolved {
                        for &or in &old_anim_rects {
                            if or.width > 0.0 && or.height > 0.0 {
                                push_clamped(
                                    &mut dirty_rects,
                                    vp_rect.x + or.x * scale - 2.0,
                                    vp_rect.y + or.y * scale - 2.0,
                                    vp_rect.x + or.right() * scale + 2.0,
                                    vp_rect.y + or.bottom() * scale + 2.0,
                                );
                            }
                        }
                        for &nid in &hover_dirty_nodes {
                            let outset = self
                                .styles
                                .get(&nid)
                                .map_or([6.0; 4], style_ink_outset);
                            match layout.node_viewport_rect_with_outset(
                                nid,
                                sx,
                                sy,
                                Some(&offsets),
                                outset,
                            ) {
                                Some(vr) if vr.width > 0.0 && vr.height > 0.0 => {
                                    push_clamped(
                                        &mut dirty_rects,
                                        vp_rect.x + vr.x * scale - 2.0,
                                        vp_rect.y + vr.y * scale - 2.0,
                                        vp_rect.x + vr.right() * scale + 2.0,
                                        vp_rect.y + vr.bottom() * scale + 2.0,
                                    );
                                }
                                Some(_) => {}
                                None => {
                                    all_resolved = false;
                                    break;
                                }
                            }
                        }
                    }
                    if all_resolved {
                        let merged = merge_dirty_rects(dirty_rects);
                        let dirty_area: u64 = merged
                            .iter()
                            .map(|r| (r.width.ceil() as u64) * (r.height.ceil() as u64))
                            .sum();
                        let dirty_spans = rects_to_viewport_row_spans(&merged, vp_y, vp_h);
                        let animation_time_ms = js.now_ms();
self.last_paint_animation_time_ms = animation_time_ms;
                        paint_webpage_rects_fast(
                            Some(&self.svg_sprites),
                            painter,
                            &mut js.fonts,
                            PaintWebpageParams {
                                doc: &js.doc,
                                layout,
                                styles: &self.styles,
                                images: &self.images,
                                svg_cache: &mut self.svg_cache,
                                frame_surfaces: Some(&self.frames.surfaces),
                                viewport_rect: vp_rect,
                                scroll_x: self.scroll_x,
                                scroll_y: self.scroll_y,
                                zoom: self.zoom,
                                animation_time_ms,
                                focused_node: self.interaction.focused,
                                caret_visible: eff_caret,
                                caret_rect: content_editable_caret,
                                search_matches: &self.search_matches,
                                active_match_idx: self.active_match,
                                selection_rects: &self.sel_rects,
                                inspected_node: self.inspected_node,
                                elem_scroll_y: Some(&offsets),
                            },
                            &merged,
                        );
                        self.retained_scroll_bufs[slot_idx].elem_scroll = cur_elem.clone();
                        if let Some(plan) = layout.scroll_blit_fixed_plan(
                            self.scroll_x / scale,
                            self.scroll_y / scale,
                            Some(&offsets),
                        ) {
                            self.retained_scroll_bufs[slot_idx].scroll_subrect = plan.scroll_subrect;
                            self.retained_scroll_bufs[slot_idx].fixed_sticky_rects = plan.overlay_rects;
                        }
                        record_svg_fingerprints(
                            &js.doc,
                            &self.styles,
                            &self.svg_cache,
                            &mut self.svg_cache_fingerprints,
                        );
                        js.record_paint();
                        self.scroll_blit_hits += 1;
                        self.last_paint_damage = TabPaintDamage {
                            incremental: true,
                            scroll_shift: None,
                            dirty_spans,
                        };
                        let pct = ((dirty_area * 100) / vp_area.max(1)).min(100) as u8;
                        return (false, true, pct);
                    }
                } else if dy != 0
                    && !elem_changed
                    && frames_offscreen_at(old_scroll_y / scale)
                    && video_matches_scroll
                    && dy.abs() <= max_shift
                    && (raw_dy - dy as f32).abs() < 1e-3
                    && let Some(new_plan) = layout.scroll_blit_fixed_plan(
                        self.scroll_x / scale,
                        self.scroll_y / scale,
                        Some(&offsets),
                    )
                {
                    // Trim stationary opaque edge-pinned `position: fixed` bars (e.g.
                    // top navbar + left sidebar) out of `painter.scroll_rect_y` so ONLY
                    // the scrollable content sub-rect shifts and ONLY newly exposed
                    // content + any non-trimmed overlays repaint!
                    let same_subrect =
                        self.retained_scroll_bufs[slot_idx].scroll_subrect == new_plan.scroll_subrect;
                    let sr = new_plan.scroll_subrect;
                    let raw_x0 = vp_rect.x + sr.x * scale;
                    let raw_y0 = vp_rect.y + sr.y * scale;
                    let raw_x1 = vp_rect.x + sr.right() * scale;
                    let raw_y1 = vp_rect.y + sr.bottom() * scale;
                    let ((sub_x0, sub_y0, sub_x1, sub_y1), used_trimmed_subrect) = if same_subrect {
                        let x0 = raw_x0.ceil().max(vp_rect.x) as i32;
                        let y0 = raw_y0.ceil().max(vp_rect.y) as i32;
                        let x1 = raw_x1.floor().min(vp_rect.right()) as i32;
                        let y1 = raw_y1.floor().min(vp_rect.bottom()) as i32;
                        if x1 - x0 >= 32 && y1 - y0 >= 32 {
                            (
                                (x0, y0, x1, y1),
                                x0 != vp_x
                                    || y0 != vp_y
                                    || x1 != vp_x + vp_w
                                    || y1 != vp_y + vp_h,
                            )
                        } else {
                            ((vp_x, vp_y, vp_x + vp_w, vp_y + vp_h), false)
                        }
                    } else {
                        ((vp_x, vp_y, vp_x + vp_w, vp_y + vp_h), false)
                    };
                    let sub_w = sub_x1 - sub_x0;
                    let sub_h = sub_y1 - sub_y0;
                    let sub_max_shift = (sub_h - 16).max(1);
                    if dy.abs() <= sub_max_shift {
                        let sub_x0_f = sub_x0 as f32;
                        let sub_y0_f = sub_y0 as f32;
                        let sub_x1_f = sub_x1 as f32;
                        let sub_y1_f = sub_y1 as f32;
                        let push_clamped_sub =
                            |list: &mut Vec<Rect>, x0: f32, y0: f32, x1: f32, y1: f32| {
                                let cx0 = x0.floor().max(sub_x0_f);
                                let cy0 = y0.floor().max(sub_y0_f);
                                let cx1 = x1.ceil().min(sub_x1_f);
                                let cy1 = y1.ceil().min(sub_y1_f);
                                if cx1 > cx0 && cy1 > cy0 {
                                    list.push(Rect {
                                        x: cx0,
                                        y: cy0,
                                        width: cx1 - cx0,
                                        height: cy1 - cy0,
                                    });
                                }
                            };
                        let mut dirty_rects: Vec<Rect> = Vec::with_capacity(
                            5 + self.retained_scroll_bufs[slot_idx].fixed_sticky_rects.len()
                                + new_plan.overlay_rects.len()
                                + hover_dirty_nodes.len() * 2,
                        );
                        // 1. Newly exposed scroll strip inside the shifted sub-rect (+2 px AA seam).
                        if dy > 0 {
                            push_clamped_sub(
                                &mut dirty_rects,
                                sub_x0_f,
                                sub_y1_f - dy as f32 - 2.0,
                                sub_x1_f,
                                sub_y1_f,
                            );
                        } else {
                            push_clamped_sub(
                                &mut dirty_rects,
                                sub_x0_f,
                                sub_y0_f,
                                sub_x1_f,
                                sub_y0_f + (-dy) as f32 + 2.0,
                            );
                        }
                        // 1b. Repaint 1-2 px fractional-edge seams along any trimmed
                        //     fixed-bar boundary (e.g. fractional zoom or fractional
                        //     sidebar width) so pixels split between the stationary
                        //     bar and the scrollable content never freeze.
                        if used_trimmed_subrect {
                            if sub_x0 > vp_x && (raw_x0 - sub_x0_f).abs() > 1e-3 {
                                push_clamped(
                                    &mut dirty_rects,
                                    raw_x0 - 2.0,
                                    vp_rect.y,
                                    sub_x0_f + 2.0,
                                    vp_rect.bottom(),
                                );
                            }
                            if sub_y0 > vp_y && (raw_y0 - sub_y0_f).abs() > 1e-3 {
                                push_clamped(
                                    &mut dirty_rects,
                                    vp_rect.x,
                                    raw_y0 - 2.0,
                                    vp_rect.right(),
                                    sub_y0_f + 2.0,
                                );
                            }
                            if sub_x1 < vp_x + vp_w && (raw_x1 - sub_x1_f).abs() > 1e-3 {
                                push_clamped(
                                    &mut dirty_rects,
                                    sub_x1_f - 2.0,
                                    vp_rect.y,
                                    raw_x1 + 2.0,
                                    vp_rect.bottom(),
                                );
                            }
                            if sub_y1 < vp_y + vp_h && (raw_y1 - sub_y1_f).abs() > 1e-3 {
                                push_clamped(
                                    &mut dirty_rects,
                                    vp_rect.x,
                                    sub_y1_f - 2.0,
                                    vp_rect.right(),
                                    raw_y1 + 2.0,
                                );
                            }
                        }
                        // 2. Shifted ghosts of prior fixed/sticky overlays that intersect the shifted sub-rect.
                        for old_r in &self.retained_scroll_bufs[slot_idx].fixed_sticky_rects {
                            push_clamped_sub(
                                &mut dirty_rects,
                                vp_rect.x + old_r.x * scale,
                                vp_rect.y + old_r.y * scale - dy as f32,
                                vp_rect.x + old_r.right() * scale,
                                vp_rect.y + old_r.bottom() * scale - dy as f32,
                            );
                        }
                        // 3. New positions of fixed/sticky overlays that intersect the shifted sub-rect.
                        for new_r in &new_plan.overlay_rects {
                            push_clamped_sub(
                                &mut dirty_rects,
                                vp_rect.x + new_r.x * scale,
                                vp_rect.y + new_r.y * scale,
                                vp_rect.x + new_r.right() * scale,
                                vp_rect.y + new_r.bottom() * scale,
                            );
                        }
                        // 4. Localized damage nodes (hover, paint-only & leaf-transform
                        //    animations, decoded images, video frames).
                        let has_trimmed_bars = sub_x0 != vp_x
                            || sub_y0 != vp_y
                            || sub_x1 != vp_x + vp_w
                            || sub_y1 != vp_y + vp_h;
                        let push_old_damage = |list: &mut Vec<Rect>, or: Rect| {
                            if or.width <= 0.0 || or.height <= 0.0 {
                                return;
                            }
                            let ox0 = vp_rect.x + or.x * scale - 2.0;
                            let oy0 = vp_rect.y + or.y * scale - 2.0;
                            let ox1 = vp_rect.x + or.right() * scale + 2.0;
                            let oy1 = vp_rect.y + or.bottom() * scale + 2.0;
                            push_clamped_sub(
                                list,
                                ox0,
                                oy0 - dy as f32,
                                ox1,
                                oy1 - dy as f32,
                            );
                            if has_trimmed_bars
                                && (ox0 < sub_x0_f
                                    || oy0 < sub_y0_f
                                    || ox1 > sub_x1_f
                                    || oy1 > sub_y1_f)
                            {
                                push_clamped(list, ox0, oy0, ox1, oy1);
                            }
                        };
                        for &or in &old_anim_rects {
                            push_old_damage(&mut dirty_rects, or);
                        }
                        let mut hover_ok = true;
                        if !hover_dirty_nodes.is_empty() {
                            let sx = self.scroll_x / scale;
                            let old_sy = old_scroll_y / scale;
                            let new_sy = self.scroll_y / scale;
                            for &nid in &hover_dirty_nodes {
                                let outset = self
                                    .styles
                                    .get(&nid)
                                    .map_or([6.0; 4], style_ink_outset);
                                if let (Some(or), Some(nr)) = (
                                    layout.node_viewport_rect_with_outset(
                                        nid,
                                        sx,
                                        old_sy,
                                        Some(&offsets),
                                        outset,
                                    ),
                                    layout.node_viewport_rect_with_outset(
                                        nid,
                                        sx,
                                        new_sy,
                                        Some(&offsets),
                                        outset,
                                    ),
                                ) {
                                    push_old_damage(&mut dirty_rects, or);
                                    if nr.width > 0.0 && nr.height > 0.0 {
                                        push_clamped(
                                            &mut dirty_rects,
                                            vp_rect.x + nr.x * scale - 2.0,
                                            vp_rect.y + nr.y * scale - 2.0,
                                            vp_rect.x + nr.right() * scale + 2.0,
                                            vp_rect.y + nr.bottom() * scale + 2.0,
                                        );
                                    }
                                } else {
                                    hover_ok = false;
                                    break;
                                }
                            }
                        }
                        if hover_ok {
                            let merged = merge_dirty_rects(dirty_rects);
                            let dirty_area: u64 = merged
                                .iter()
                                .map(|r| (r.width.ceil() as u64) * (r.height.ceil() as u64))
                                .sum();
                            if !merged.is_empty() && dirty_area * 10 <= vp_area * 9 {
                                let dirty_spans =
                                    rects_to_viewport_row_spans(&merged, vp_y, vp_h);
                                painter.scroll_rect_y(
                                    sub_x0 as usize,
                                    sub_y0 as usize,
                                    sub_w as usize,
                                    sub_h as usize,
                                    dy as isize,
                                );
                                let animation_time_ms = js.now_ms();
self.last_paint_animation_time_ms = animation_time_ms;
                                paint_webpage_rects_fast(
                                    Some(&self.svg_sprites),
                                    painter,
                                    &mut js.fonts,
                                    PaintWebpageParams {
                                        doc: &js.doc,
                                        layout,
                                        styles: &self.styles,
                                        images: &self.images,
                                        svg_cache: &mut self.svg_cache,
                                        frame_surfaces: Some(&self.frames.surfaces),
                                        viewport_rect: vp_rect,
                                        scroll_x: self.scroll_x,
                                        scroll_y: self.scroll_y,
                                        zoom: self.zoom,
                                        animation_time_ms,
                                        focused_node: self.interaction.focused,
                                        caret_visible: eff_caret,
                                        caret_rect: content_editable_caret,
                                        search_matches: &self.search_matches,
                                        active_match_idx: self.active_match,
                                        selection_rects: &self.sel_rects,
                                        inspected_node: self.inspected_node,
                                        elem_scroll_y: Some(&offsets),
                                    },
                                    &merged,
                                );
                                self.retained_scroll_bufs[slot_idx].scroll_y = self.scroll_y;
                                self.retained_scroll_bufs[slot_idx].scroll_subrect =
                                    new_plan.scroll_subrect;
                                self.retained_scroll_bufs[slot_idx].fixed_sticky_rects =
                                    new_plan.overlay_rects;
                                record_svg_fingerprints(
                                    &js.doc,
                                    &self.styles,
                                    &self.svg_cache,
                                    &mut self.svg_cache_fingerprints,
                                );
                                js.record_paint();
                                self.scroll_blit_hits += 1;
                                self.last_paint_damage = TabPaintDamage {
                                    incremental: true,
                                    scroll_shift: Some(ferrum_platform::GpuScrollShift {
                                        rect: ferrum_platform::PixelBox {
                                            x: (sub_x0 - vp_x).max(0) as u32,
                                            y: (sub_y0 - vp_y).max(0) as u32,
                                            width: sub_w.max(0) as u32,
                                            height: sub_h.max(0) as u32,
                                        },
                                        dy,
                                    }),
                                    dirty_spans,
                                };
                                let pct = ((dirty_area * 100) / vp_area.max(1)).min(100) as u8;
                                return (false, true, pct);
                            }
                        }
                    }
                }
            }

            let paint_rect = effective_dirty.unwrap_or(vp_rect);
            let animation_time_ms = js.now_ms();
self.last_paint_animation_time_ms = animation_time_ms;
            paint_webpage_rects_fast(
                Some(&self.svg_sprites),
                painter,
                &mut js.fonts,
                PaintWebpageParams {
                    doc: &js.doc,
                    layout,
                    styles: &self.styles,
                    images: &self.images,
                    svg_cache: &mut self.svg_cache,
                    frame_surfaces: Some(&self.frames.surfaces),
                    viewport_rect: vp_rect,
                    scroll_x: self.scroll_x,
                    scroll_y: self.scroll_y,
                    zoom: self.zoom,
                    animation_time_ms,
                    focused_node: self.interaction.focused,
                    caret_visible,
                    caret_rect: content_editable_caret,
                    search_matches: &self.search_matches,
                    active_match_idx: self.active_match,
                    selection_rects: &self.sel_rects,
                    inspected_node: self.inspected_node,
                    elem_scroll_y: Some(&offsets),
                },
                &[paint_rect],
            );
            if let Some(popup) = &self.select_popup
                && let Some(geom) = select_popup_geometry_for_parts(
                    js,
                    layout,
                    &self.frames,
                    &self.elem_scroll_x,
                    &self.elem_scroll_y,
                    self.scroll_x,
                    self.scroll_y,
                    self.zoom,
                    popup,
                    fonts,
                    vp_rect,
                )
            {
                paint_select_popup(painter, fonts, popup, &geom, vp_rect, self.zoom);
            }
            record_svg_fingerprints(
                &js.doc,
                &self.styles,
                &self.svg_cache,
                &mut self.svg_cache_fingerprints,
            );
            js.record_paint();

            // Record clean retained scroll state for this buffer slot after full paint.
            if effective_dirty.is_none()
                && exact_vp
                && !self.has_fixed_bg
                && frames_offscreen_now
                && self.search_matches.is_empty()
                && self.sel_rects.is_empty()
                && self.inspected_node.is_none()
                && self.select_popup.is_none()
                && let Some(plan) = layout.scroll_blit_fixed_plan(
                    self.scroll_x / scale,
                    self.scroll_y / scale,
                    Some(&offsets),
                )
            {
                let entry = RetainedScrollBuf {
                    buf_ptr: painter.pixels.as_ptr() as usize,
                    painter_w: painter.width,
                    painter_h: painter.height,
                    vp_x,
                    vp_y,
                    vp_w,
                    vp_h,
                    nav_gen: self.nav_generation,
                    layout_ptr: cur_layout_ptr.unwrap(),
                    styles_ptr,
                    paint_epoch: self.paint_epoch,
                    doc_dirty_gen: js.doc.visual_generation,
                    canvas_gen: js.doc.canvas_generation,
                    images_len: self.images.len(),
                    fullscreen_len: js.doc.fullscreen.len(),
                    focused_hash,
                    active: self.interaction.active,
                    zoom_bits: self.zoom.to_bits(),
                    dark_mode: self.dark_mode,
                    caret_visible: eff_caret,
                    scroll_x_bits: self.scroll_x.to_bits(),
                    scroll_y: self.scroll_y,
                    elem_scroll: elem_scroll_snapshot(&self.elem_scroll_x, &self.elem_scroll_y),
                    scroll_subrect: plan.scroll_subrect,
                    fixed_sticky_rects: plan.overlay_rects,
                    pending_old_rects: Vec::new(),
                    pending_damage_nodes: Vec::new(),
                };
                if let Some(pos) = self
                    .retained_scroll_bufs
                    .iter()
                    .position(|e| e.buf_ptr == entry.buf_ptr)
                {
                    self.retained_scroll_bufs[pos] = entry;
                } else {
                    if self.retained_scroll_bufs.len() >= 4 {
                        self.retained_scroll_bufs.remove(0);
                    }
                    self.retained_scroll_bufs.push(entry);
                }
            } else {
                self.retained_scroll_bufs.retain(|e| e.buf_ptr != buf_ptr);
            }

            let dirty_pct = if let Some(dr) = effective_dirty {
                self.last_paint_damage = TabPaintDamage {
                    incremental: true,
                    scroll_shift: None,
                    dirty_spans: rects_to_viewport_row_spans(&[dr], vp_y, vp_h),
                };
                let vp_area = (vp_rect.width.ceil().max(1.0) as u64)
                    * (vp_rect.height.ceil().max(1.0) as u64);
                let area = (dr.width.ceil().max(0.0) as u64) * (dr.height.ceil().max(0.0) as u64);
                ((area * 100) / vp_area.max(1)).min(100) as u8
            } else {
                self.last_paint_damage = TabPaintDamage {
                    incremental: false,
                    scroll_shift: None,
                    dirty_spans: vec![(0, vp_h.max(0) as u32)],
                };
                100
            };
            (effective_dirty.is_some(), false, dirty_pct)
        } else {
            self.retained_scroll_bufs.clear();
            let bg = if self.dark_mode {
                [15, 17, 23, 255]
            } else {
                [255, 255, 255, 255]
            };
            painter.fill_rect(vp_rect.x, vp_rect.y, vp_rect.width, vp_rect.height, bg);
            (false, false, 100)
        }
    }

    // Internal controls may open a native menu, never change preferences.
    // This path is reached only from a real click or key press. In particular
    // a link, script, history entry or URL fragment cannot activate a setting.
    fn request_preferences(&mut self, node: NodeId) -> bool {
        if self.url.scheme != "about" || self.url.opaque.as_deref() != Some("settings")
            || self.frames.context.is_some()
        {
            return false;
        }
        let Some(doc) = self.doc() else { return false };
        let target = doc.as_element(node).or_else(|| {
            doc.nodes.get(node.0)?.parent.and_then(|id| doc.as_element(id))
        });
        if !target.is_some_and(|el| el.tag_name == "button"
            && el.get_attr("id") == Some("edit-preferences") && !el.disabled)
        {
            return false;
        }
        self.preferences_request = self.preferences_request.wrapping_add(1);
        self.preferences_pending = true;
        true
    }

    // --- Webpage Mouse & Keyboard Interaction ---

    pub fn is_capturing_pointer(&self) -> bool {
        if let Some(w) = &self.worker {
            return w.pointer_captured;
        }
        self.active_range.is_some()
            || self.js.as_ref().is_some_and(|js| js.has_any_pointer_capture(1))
            || self
                .frames
                .pressed
                .is_some_and(|id| self.frames.child_is_capturing(id))
    }

    pub(super) fn set_active_node(&mut self, next: Option<NodeId>) -> bool {
        if self.interaction.active == next {
            return false;
        }
        self.interaction.active = next;
        if let Some(js) = &mut self.js {
            js.view.sources.interaction.active = next;
            js.view.invalidate();
        }
        self.layout_deferrable = false;
        self.needs_style_and_layout = true;
        self.bump_paint_epoch();
        self.needs_repaint = true;
        true
    }

    fn active_select_popup_geometry(&mut self, vp_rect: Rect) -> Option<SelectPopupGeometry> {
        let popup = self.select_popup.as_ref()?;
        let layout = self.layout.as_ref()?;
        let js = self.js.as_mut()?;
        let realm = js.active_realm_for_connected_node(popup.select_node)?;
        if realm == 0 {
            let offsets = ScrollAxes {
                x: &self.elem_scroll_x,
                y: &self.elem_scroll_y,
            };
            return select_popup_geometry(
                layout,
                &mut js.fonts,
                popup,
                vp_rect,
                self.scroll_x,
                self.scroll_y,
                self.zoom,
                Some(&offsets),
            );
        }
        let anchor = frames::mirror_select_popup_anchor_parts(
            js,
            layout,
            &self.frames,
            &self.elem_scroll_x,
            &self.elem_scroll_y,
            self.scroll_x,
            self.scroll_y,
            self.zoom,
            realm,
            popup.select_node,
            vp_rect,
        )?;
        Some(select_popup_geometry_for_anchor(
            anchor,
            &mut js.fonts,
            popup,
            vp_rect,
            self.zoom,
        ))
    }

    pub(super) fn select_popup_visible_count(&mut self) -> usize {
        let vp = Rect {
            x: 0.0,
            y: 0.0,
            width: self.viewport_w,
            height: self.viewport_h,
        };
        if let Some(geom) = self.active_select_popup_geometry(vp) {
            return geom.visible_count.max(1);
        }
        10
    }

    pub(super) fn sync_select_popup(&mut self) -> bool {
        let Some(old) = self.select_popup.as_ref() else {
            return false;
        };
        let select_id = old.select_node;
        let Some(js) = &self.js else {
            self.select_popup = None;
            self.bump_paint_epoch();
            self.needs_repaint = true;
            return false;
        };
        let Some(realm) = js.active_realm_for_connected_node(select_id) else {
            self.select_popup = None;
            self.bump_paint_epoch();
            self.needs_repaint = true;
            return false;
        };
        if js.focused_node != Some(select_id) || ferrum_js::forms::disabled(&js.doc, select_id) {
            self.select_popup = None;
            self.bump_paint_epoch();
            self.needs_repaint = true;
            return false;
        }
        let styles = if realm == 0 {
            &self.styles
        } else {
            &js.view.styles
        };
        let Some(mut fresh) =
            SelectPopup::from_dom(&js.doc, select_id, styles, self.dark_mode)
        else {
            self.select_popup = None;
            self.bump_paint_epoch();
            self.needs_repaint = true;
            return false;
        };
        if fresh.items == old.items {
            return true;
        }
        let old_opt = old.highlighted_option();
        let old_idx = old.highlighted;
        let old_scroll = old.scroll_offset;
        let preserved = old_opt.and_then(|nid| {
            fresh
                .items
                .iter()
                .position(|it| it.option_node == Some(nid) && !it.disabled)
        });
        fresh.highlighted = preserved
            .or_else(|| {
                old_idx.and_then(|idx| {
                    let start = idx.min(fresh.items.len());
                    (start..fresh.items.len())
                        .find(|&i| fresh.items[i].option_node.is_some() && !fresh.items[i].disabled)
                        .or_else(|| {
                            (0..start).rev().find(|&i| {
                                fresh.items[i].option_node.is_some() && !fresh.items[i].disabled
                            })
                        })
                })
            })
            .or(fresh.highlighted);
        fresh.scroll_offset = old_scroll;
        self.select_popup = Some(fresh);
        let vis = self.select_popup_visible_count();
        if let Some(p) = &mut self.select_popup {
            p.ensure_highlighted_visible(vis);
        }
        self.bump_paint_epoch();
        self.needs_repaint = true;
        true
    }

    pub(super) fn open_select_popup(&mut self, select_id: NodeId) -> bool {
        let Some(js) = &self.js else {
            return false;
        };
        let Some(realm) = js.active_realm_for_connected_node(select_id) else {
            return false;
        };
        if js.focused_node != Some(select_id) || ferrum_js::forms::disabled(&js.doc, select_id) {
            return false;
        }
        let styles = if realm == 0 {
            &self.styles
        } else {
            &js.view.styles
        };
        if let Some(popup) =
            SelectPopup::from_dom(&js.doc, select_id, styles, self.dark_mode)
        {
            self.select_popup = Some(popup);
            let vis = self.select_popup_visible_count();
            if let Some(p) = &mut self.select_popup {
                p.ensure_highlighted_visible(vis);
            }
            self.bump_paint_epoch();
            self.needs_repaint = true;
            true
        } else {
            false
        }
    }

    pub(super) fn commit_select_option(&mut self, select_id: NodeId, opt_id: NodeId) {
        let Some(js) = &mut self.js else {
            return;
        };
        let Some(realm) = js.active_realm_for_connected_node(select_id) else {
            return;
        };
        if !ferrum_js::forms::options(&js.doc, select_id).contains(&opt_id)
            || ferrum_js::forms::disabled(&js.doc, select_id)
            || ferrum_js::forms::disabled(&js.doc, opt_id)
        {
            return;
        }
        let prev = ferrum_js::forms::selected(&js.doc, select_id);
        if !prev.contains(&opt_id) {
            if realm == 0 {
                ferrum_js::forms::select_option(&mut js.doc, select_id, Some(opt_id));
                ferrum_js::forms::changed(js, select_id);
                js.view.invalidate();
                self.layout_deferrable = false;
                self.needs_style_and_layout = true;
            } else if let Some(prev_realm) = js.enter_active_realm(realm) {
                ferrum_js::forms::select_option(&mut js.doc, select_id, Some(opt_id));
                js.doc.mark_tree_mutated(select_id);
                ferrum_js::forms::changed(js, select_id);
                js.doc.mark_dirty();
                js.leave_realm(prev_realm);
            }
        }
        if js.focus_changed {
            js.focus_changed = false;
            let main_focused = js.focused_node_in_main_realm();
            if self.interaction.focused != main_focused {
                self.interaction.focused = main_focused;
                self.layout_deferrable = false;
                self.needs_style_and_layout = true;
            }
        }
        self.bump_paint_epoch();
        self.needs_repaint = true;
    }

    pub(super) fn range_hit_in_realm(
        &self,
        realm: u16,
        node: NodeId,
        el: &ferrum_html::ElementData,
        vp_rect: Rect,
        sx: f32,
        sy: f32,
    ) -> Option<(f32, bool)> {
        let layout = self.layout.as_ref()?;
        if realm == 0 {
            let offsets = ScrollAxes {
                x: &self.elem_scroll_x,
                y: &self.elem_scroll_y,
            };
            return range_hit_at_point(
                layout,
                node,
                el,
                vp_rect,
                sx,
                sy,
                self.scroll_x,
                self.scroll_y,
                self.zoom,
                Some(&offsets),
            );
        }
        let js = self.js.as_ref()?;
        frames::mirror_range_hit_parts(
            js,
            layout,
            &self.frames,
            &self.elem_scroll_x,
            &self.elem_scroll_y,
            self.scroll_x,
            self.scroll_y,
            self.zoom,
            realm,
            node,
            el,
            vp_rect,
            sx,
            sy,
        )
    }

    pub(super) fn finish_range_drag_change(&mut self, drag: ActiveRangeDrag) {
        let Some(js) = &mut self.js else { return };
        if drag.realm == 0 {
            let final_changed = drag.changed
                || js
                    .doc
                    .as_element(drag.node)
                    .is_some_and(|e| e.range_value_string() != drag.initial_value);
            if final_changed {
                dispatch_dom_event(
                    js,
                    Some(drag.node),
                    DomEventInit {
                        event_type: String::from("change"),
                        bubbles: true,
                        cancelable: false,
                        ..Default::default()
                    },
                );
                if js.dom_mutated {
                    self.layout_deferrable = false;
                    self.needs_style_and_layout = true;
                }
                self.bump_paint_epoch();
                self.needs_repaint = true;
            }
        } else if js.active_realm_for_connected_node(drag.node) == Some(drag.realm) {
            let final_changed = drag.changed
                || js
                    .doc
                    .as_element(drag.node)
                    .is_some_and(|e| e.range_value_string() != drag.initial_value);
            if final_changed
                && let Some(prev) = js.enter_active_realm(drag.realm)
            {
                dispatch_dom_event(
                    js,
                    Some(drag.node),
                    DomEventInit {
                        event_type: String::from("change"),
                        bubbles: true,
                        cancelable: false,
                        ..Default::default()
                    },
                );
                js.doc.mark_dirty();
                js.leave_realm(prev);
                self.bump_paint_epoch();
                self.needs_repaint = true;
            }
        }
    }

    pub(super) fn update_range_at(
        &mut self,
        realm: u16,
        node: NodeId,
        vp_rect: Rect,
        sx: f32,
        sy: f32,
        grab_offset_frac: f32,
    ) -> bool {
        let new_val = {
            let (Some(layout), Some(js)) = (&self.layout, &self.js) else {
                return false;
            };
            if realm != 0 && js.active_realm_for_connected_node(node) != Some(realm) {
                return false;
            }
            let Some(el) = js
                .doc
                .as_element(node)
                .filter(|e| e.is_range_control() && !e.disabled)
            else {
                return false;
            };
            if ferrum_js::forms::disabled(&js.doc, node) {
                return false;
            }
            let hit = if realm == 0 {
                let offsets = ScrollAxes {
                    x: &self.elem_scroll_x,
                    y: &self.elem_scroll_y,
                };
                range_hit_at_point(
                    layout,
                    node,
                    el,
                    vp_rect,
                    sx,
                    sy,
                    self.scroll_x,
                    self.scroll_y,
                    self.zoom,
                    Some(&offsets),
                )
            } else {
                frames::mirror_range_hit_parts(
                    js,
                    layout,
                    &self.frames,
                    &self.elem_scroll_x,
                    &self.elem_scroll_y,
                    self.scroll_x,
                    self.scroll_y,
                    self.zoom,
                    realm,
                    node,
                    el,
                    vp_rect,
                    sx,
                    sy,
                )
            };
            let Some((raw_frac, _)) = hit else {
                return false;
            };
            let frac = (raw_frac + grab_offset_frac).clamp(0.0, 1.0);
            let spec = el.range_spec();
            let old_val = el.range_value_string();
            let next = spec.format(spec.value_from_fraction(frac));
            if next == old_val {
                return false;
            }
            next
        };
        let Some(js) = &mut self.js else {
            return false;
        };
        if let Some(el_mut) = js.doc.as_element_mut(node) {
            el_mut.assign_value(new_val);
        }
        js.doc.mark_tree_mutated(node);
        js.dom_mutated = true;
        if realm == 0 {
            dispatch_dom_event(
                js,
                Some(node),
                DomEventInit {
                    event_type: String::from("input"),
                    bubbles: true,
                    cancelable: false,
                    ..Default::default()
                },
            );
        } else if let Some(prev) = js.enter_active_realm(realm) {
            dispatch_dom_event(
                js,
                Some(node),
                DomEventInit {
                    event_type: String::from("input"),
                    bubbles: true,
                    cancelable: false,
                    ..Default::default()
                },
            );
            js.doc.mark_dirty();
            js.leave_realm(prev);
        }
        if js.focus_changed {
            js.focus_changed = false;
            let main_focused = js.focused_node_in_main_realm();
            if self.interaction.focused != main_focused {
                self.interaction.focused = main_focused;
                self.layout_deferrable = false;
                self.needs_style_and_layout = true;
            }
        }
        if realm == 0 && js.dom_mutated {
            self.layout_deferrable = false;
            self.needs_style_and_layout = true;
        }
        self.bump_paint_epoch();
        self.needs_repaint = true;
        true
    }

    /// Inverse-maps viewport CSS coordinates `(client_x, client_y)` into `node`'s
    /// local border-box offset, matching ordinary hit testing under CSS transforms.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn local_offset_for_node(
        layout: Option<&LayoutTree>,
        scroll_x: f32,
        scroll_y: f32,
        zoom: f32,
        elem_scroll_x: &HashMap<NodeId, f32>,
        elem_scroll_y: &HashMap<NodeId, f32>,
        js: &JsRuntime,
        node: NodeId,
        client_x: f32,
        client_y: f32,
    ) -> Option<(f32, f32)> {
        let scale = zoom.max(0.1);
        if let Some(tree) = layout {
            let offsets = ScrollAxes { x: elem_scroll_x, y: elem_scroll_y };
            if let Some(off) = tree.viewport_point_to_node_offset(
                node,
                client_x,
                client_y,
                scroll_x / scale,
                scroll_y / scale,
                Some(&offsets),
            ) {
                return Some(off);
            }
        }
        js.client_box(node)
            .map(|(left, top, _, _)| (client_x - left, client_y - top))
    }

    pub(super) fn lowest_common_inclusive_ancestor(doc: &Document, a: NodeId, b: NodeId) -> Option<NodeId> {
        if a == b {
            return doc.as_element(a).map(|_| a);
        }
        let mut chain_a = Vec::new();
        let mut cur = Some(a);
        let mut hops = 0usize;
        while let Some(id) = cur {
            chain_a.push(id);
            hops += 1;
            if hops > doc.nodes.len() {
                break;
            }
            cur = doc
                .assigned_slot(id)
                .or_else(|| doc.nodes.get(id.0).and_then(|n| n.parent))
                .or_else(|| doc.shadow(id).map(|s| s.host));
        }
        let mut cur = Some(b);
        hops = 0;
        while let Some(id) = cur {
            if chain_a.contains(&id) && doc.as_element(id).is_some() {
                return Some(id);
            }
            hops += 1;
            if hops > doc.nodes.len() {
                break;
            }
            cur = doc
                .assigned_slot(id)
                .or_else(|| doc.nodes.get(id.0).and_then(|n| n.parent))
                .or_else(|| doc.shadow(id).map(|s| s.host));
        }
        None
    }

    pub fn hit_test(&self, vp_rect: Rect, screen_x: f32, screen_y: f32) -> Option<HitResult> {
        if !vp_rect.contains(screen_x,screen_y) {return None;}
        if let Some(w)=&self.worker {return w.hit(screen_x,screen_y);}
        let (Some(js), Some(layout)) = (&self.js, &self.layout) else {
            return None;
        };
        hit_test_webpage_styled(
            &js.doc,
            layout,
            Some(&self.styles),
            Some(&self.svg_sprites),
            vp_rect,
            screen_x,
            screen_y,
            self.scroll_x,
            self.scroll_y,
            self.zoom,
            Some(&ScrollAxes { x: &self.elem_scroll_x, y: &self.elem_scroll_y }),
        )
    }

    pub fn handle_mouse_move(
        &mut self,
        vp_rect: Rect,
        sx: f32,
        sy: f32,
        mods: Modifiers,
        fonts: &mut FontSystem,
    ) -> CursorIcon {
        if let Some(w) = &self.worker {
            return w.motion(vp_rect, sx, sy, mods);
        }
        self.handle_mouse_move_with_hit(vp_rect, sx, sy, mods, fonts).0
    }

    pub(super) fn handle_mouse_move_with_hit(
        &mut self,
        vp_rect: Rect,
        sx: f32,
        sy: f32,
        mods: Modifiers,
        fonts: &mut FontSystem,
    ) -> (CursorIcon, Option<HitResult>) {
        self.sync_select_popup();
        if let Some(geom) = self.active_select_popup_geometry(vp_rect)
            && geom.popup_rect.contains(sx, sy)
        {
            if let Some(popup) = &mut self.select_popup
                && let Some(idx) = select_popup_hit_item(&geom, popup, sx, sy)
                && let Some(item) = popup.items.get(idx)
                && item.option_node.is_some()
                && !item.disabled
                && popup.highlighted != Some(idx)
            {
                popup.highlighted = Some(idx);
                self.bump_paint_epoch();
                self.needs_repaint = true;
            }
            return (CursorIcon::Pointer, None);
        }
        if let Some(id) = self.frames.pressed
            && self.frames.child_is_capturing(id)
            && let Some((vp, x, y)) = self.frame_coords(id, vp_rect, sx, sy)
        {
            let cursor = self.in_frame(id, |child| child.handle_mouse_move(vp, x, y, mods, fonts));
            self.hovered_link = self.child(id).hovered_link.clone();
            self.needs_repaint = true;
            return (cursor, None);
        }
        if let Some((cap_realm, _)) = self
            .js
            .as_ref()
            .and_then(|js| js.pointer_capture_realm(1))
            .filter(|&(r, _)| r != 0)
            && self.mirror_captured_pointer_move(cap_realm, vp_rect, sx, sy, mods)
        {
            return (CursorIcon::Default, None);
        }
        let has_capture = self.js.as_ref().is_some_and(|js| js.has_any_pointer_capture(1));
        let range_drag = (self.mouse_buttons_mask & 1 != 0)
            .then(|| {
                self.active_range
                    .as_ref()
                    .map(|r| (r.realm, r.node, r.grab_offset_frac))
            })
            .flatten();
        if !vp_rect.contains(sx, sy) {
            if let Some((realm, node, grab_offset)) = range_drag {
                if self.update_range_at(realm, node, vp_rect, sx, sy, grab_offset)
                    && let Some(drag) = &mut self.active_range
                {
                    drag.changed = true;
                }
            }
            if has_capture {
                let loc = pointer::Location { vp: vp_rect, x: sx, y: sy, mods };
                self.point(loc, None, None, true);
                return (CursorIcon::Default, None);
            }
            if range_drag.is_some() {
                return (CursorIcon::Pointer, None);
            }
            self.leave_pointer();
            return (CursorIcon::Default, None);
        }
        let now = std::time::Instant::now();
        if self.select_popup.is_none()
            && !has_capture
            && range_drag.is_none()
            && self.mouse_buttons_mask == 0
            && !self.selecting_text
            && !self.is_capturing_pointer()
            && self.is_scroll_hover_suppressed(now)
        {
            self.pointer.last = Some(pointer::Location {
                vp: vp_rect,
                x: sx,
                y: sy,
                mods,
            });
            self.pointer
                .schedule_retest_after(now + std::time::Duration::from_millis(120));
            return (self.cached_cursor_icon(), None);
        }
        let loc = pointer::Location { vp: vp_rect, x: sx, y: sy, mods };
        let hit = self.hit_test(vp_rect, sx, sy);
        let frame = if has_capture { None } else { self.frame_at(vp_rect, sx, sy) };
        self.point(loc, hit.as_ref(), frame.map(|f| f.0), true);
        if let Some((realm, node, grab_offset)) = range_drag {
            if self.update_range_at(realm, node, vp_rect, sx, sy, grab_offset)
                && let Some(drag) = &mut self.active_range
            {
                drag.changed = true;
            }
            return (CursorIcon::Pointer, hit);
        }
        if let Some((id, vp, x, y)) = frame {
            let cursor = if self.frames.is_visual_mirror(id) {
                self.mirror_mouse_move(id, vp, x, y, mods, fonts)
            } else {
                let cursor = self.in_frame(id, |child| child.handle_mouse_move(vp, x, y, mods, fonts));
                self.hovered_link = self.child(id).hovered_link.clone();
                cursor
            };
            self.needs_repaint = true;
            return (cursor, hit);
        }
        if self.mouse_buttons_mask & 1 != 0
            && let Some(pid) = self.frames.pressed
            && self.frames.is_visual_mirror(pid)
            && self.mirror_is_selecting()
            && let Some((vp, x, y)) = self.frame_coords(pid, vp_rect, sx, sy)
            && self.mirror_drag_select(pid, vp, x, y)
        {
            return (CursorIcon::Text, hit);
        }
        // Handle webpage drag text selection
        if self.selecting_text
            && let (Some(anchor), Some(lt)) = (self.sel_anchor_page, &self.layout)
        {
            let cur_page = (
                (sx - vp_rect.x + self.scroll_x) / self.zoom.max(0.1),
                (sy - vp_rect.y + self.scroll_y) / self.zoom.max(0.1),
            );
            let dist = ((cur_page.0 - anchor.0).powi(2) + (cur_page.1 - anchor.1).powi(2)).sqrt();
            if dist > 6.0 {
                let (txt, rects) = lt.extract_selected_text(anchor, cur_page);
                self.selected_text = txt;
                self.sel_rects = rects;
                self.needs_repaint = true;
            }
        }

        if self.mouse_buttons_mask & 1 != 0 && let Some(h) = &hit
            && Some(h.node) == self.interaction.focused && self.interaction.active == Some(h.node)
            && let (Some(layout), Some(js)) = (&self.layout, &mut self.js)
            && let Some(el) = js.doc.as_element_mut(h.node).filter(|e| e.is_text_control())
            && let Some(pos) = ferrum_layout::text_control_offset(layout, &mut js.fonts, h.node, el,
                (h.offset_x, h.offset_y), self.zoom, true)
        {
            if el.select_temporal_segment_at_display_offset(pos, true) {
                el.selection = None;
                js.doc.mark_tree_mutated(h.node);
            } else {
                let before = el.selection;
                el.selection = Some((el.selection_ends().0, pos));
                if el.selection != before {
                    js.queue_select_event(h.node);
                }
            }
            self.needs_repaint = true;
        }

        if self.selecting_text {
            return (CursorIcon::Text, hit);
        }

        let mut cursor = CursorIcon::Default;
        if let Some(ref h) = hit {
            if h.cursor_pointer {
                cursor = CursorIcon::Pointer;
            } else if let (Some(fid), Some(js)) = (h.form_input, &self.js)
                && let Some(el) = js.doc.as_element(fid)
            {
                let it = el.get_attr("type").unwrap_or("text");
                if el.tag_name == "textarea"
                    || (el.tag_name == "input"
                        && !matches!(
                            it,
                            "submit" | "button" | "reset" | "checkbox" | "radio" | "range"
                        ))
                {
                    cursor = CursorIcon::Text;
                }
            } else if let Some(js) = &self.js
                && ferrum_js::content_editable::editing_host(js, h.node).is_some()
            {
                cursor = CursorIcon::Text;
            }
        }
        (cursor, hit)
    }

    pub fn handle_mouse_down(
        &mut self,
        vp_rect: Rect,
        button: MouseButton,
        sx: f32,
        sy: f32,
        mods: Modifiers,
        fonts: &mut FontSystem,
    ) {
        if let Some(w) = &self.worker {
            w.post(Command::MouseDown(vp_rect,button,sx,sy,mods));
            return;
        }
        self.sync_select_popup();
        if self.select_popup.is_some() {
            if button == MouseButton::Left {
                let mut popup_hit: Option<(NodeId, Option<NodeId>)> = None;
                let mut inside_popup = false;
                if let Some(geom) = self.active_select_popup_geometry(vp_rect)
                    && geom.popup_rect.contains(sx, sy)
                    && let Some(popup) = &self.select_popup
                {
                    inside_popup = true;
                    let opt = select_popup_hit_item(&geom, popup, sx, sy)
                        .and_then(|idx| popup.items.get(idx))
                        .filter(|it| !it.disabled)
                        .and_then(|it| it.option_node);
                    popup_hit = Some((popup.select_node, opt));
                }
                if inside_popup {
                    self.popup_click_consumed = true;
                    if let Some((select_id, Some(opt_id))) = popup_hit {
                        self.select_popup = None;
                        self.commit_select_option(select_id, opt_id);
                    }
                    return;
                }
                let prev_select = self.select_popup.take().map(|p| p.select_node);
                self.bump_paint_epoch();
                self.needs_repaint = true;
                if let Some(prev_id) = prev_select {
                    let same_control = self
                        .hit_test(vp_rect, sx, sy)
                        .is_some_and(|hit| hit.node == prev_id || hit.form_input == Some(prev_id))
                        || self.mirror_hits_live_node(vp_rect, sx, sy, prev_id);
                    if same_control {
                        self.popup_click_consumed = true;
                        return;
                    }
                }
            } else {
                self.select_popup = None;
                self.bump_paint_epoch();
                self.needs_repaint = true;
            }
        }
        if let Some(id) = self.frames.pressed
            && self.frames.child_is_capturing(id)
            && let Some((vp, x, y)) = self.frame_coords(id, vp_rect, sx, sy)
        {
            self.in_frame(id, |child| child.handle_mouse_down(vp, button, x, y, mods, fonts));
            self.needs_repaint = true;
            return;
        }
        if let Some((cap_realm, _)) = self
            .js
            .as_ref()
            .and_then(|js| js.pointer_capture_realm(1))
            .filter(|&(r, _)| r != 0)
            && self.mirror_captured_pointer_down(cap_realm, button, vp_rect, sx, sy, mods)
        {
            return;
        }
        let outer_capturing = self
            .js
            .as_ref()
            .is_some_and(|js| js.has_any_pointer_capture(1))
            || self.active_range.is_some();
        let mirror_chorded = self
            .frames
            .pressed
            .is_some_and(|p| self.frames.is_visual_mirror(p));
        if !outer_capturing
            && (self.mouse_buttons_mask == 0 || mirror_chorded)
            && let Some((id, vp, x, y)) = self.frame_at(vp_rect, sx, sy)
        {
            if mirror_chorded && self.frames.pressed != Some(id) {
                let bit = match button {
                    MouseButton::Left => 1,
                    MouseButton::Right => 2,
                    MouseButton::Middle => 4,
                };
                self.mouse_buttons_mask |= bit;
                return;
            }
            if self.frames.is_visual_mirror(id) {
                if self.mirror_mouse_down(id, vp_rect, sx, sy, vp, button, x, y, mods, fonts) {
                    self.popup_open_origin = Some((sx, sy));
                }
                self.needs_repaint = true;
                return;
            }
            if button == MouseButton::Left {
                self.clear_selection();
            }
            self.mirror_blur();
            self.frames.focus = Some(id);
            self.frames.pressed = Some(id);
            if let Some(js) = &mut self.js {
                input::move_focus(js, Some(id), &mut self.edited_field);
                self.interaction.focused = js.focused_node_in_main_realm();
            }
            self.in_frame(id, |child| child.handle_mouse_down(vp, button, x, y, mods, fonts));
            self.needs_repaint = true;
            return;
        }
        if mirror_chorded {
            let bit = match button {
                MouseButton::Left => 1,
                MouseButton::Right => 2,
                MouseButton::Middle => 4,
            };
            self.mouse_buttons_mask |= bit;
            return;
        }
        if let Some(id) = self.frames.focus
            && !self.frames.is_visual_mirror(id)
        {
            self.frames.focus = None;
            if self.frames.has_child(id) {
                let child = self.child(id);
                if let Some(js) = &mut child.js {
                    input::move_focus(js, None, &mut child.edited_field);
                }
            }
        }
        let bit = match button {
            MouseButton::Left => 1,
            MouseButton::Right => 2,
            MouseButton::Middle => 4,
        };
        let hit = self.hit_test(vp_rect, sx, sy);
        self.point(pointer::Location {vp: vp_rect, x: sx, y: sy, mods}, hit.as_ref(), None, false);
        let start = self.mouse_buttons_mask == 0;
        self.mouse_buttons_mask |= bit;
        if button==MouseButton::Left && let Some(js)=&mut self.js {js.note_user_input();}

        if button == MouseButton::Left {
            self.clear_selection();
            let is_canvas = hit
                .as_ref()
                .and_then(|h| self.js.as_ref()?.doc.as_element(h.node))
                .is_some_and(|e| e.tag_name == "canvas");
            let is_editable = self.js.as_ref().is_some_and(|js| {
                hit.as_ref()
                    .is_some_and(|h| ferrum_js::content_editable::editing_host(js, h.node).is_some())
            });
            let is_interactive = hit
                .as_ref()
                .is_some_and(|h| h.form_input.is_some() || h.link_href.is_some() || is_canvas || h.media_action.is_some())
                || is_editable;
            if !is_interactive && !outer_capturing {
                let page_pt = (
                    (sx - vp_rect.x + self.scroll_x) / self.zoom.max(0.1),
                    (sy - vp_rect.y + self.scroll_y) / self.zoom.max(0.1),
                );
                self.selecting_text = true;
                self.sel_anchor_page = Some(page_pt);
            }
        }

        let mut effective_left_target: Option<NodeId> = hit.as_ref().map(|h| h.node);
        let mut start_range_node: Option<(NodeId, String)> = None;
        let mut open_select_node: Option<NodeId> = None;

        if let Some(js) = &mut self.js {
            let client_x = (sx - vp_rect.x) / self.zoom;
            let client_y = (sy - vp_rect.y) / self.zoom;
            let btn_num = match button {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
            };
            js.set_pointer_active(1, true, self.mouse_buttons_mask != 0);
            let base_init = DomEventInit {
                client_x,
                client_y,
                offset_x: hit.as_ref().map(|h| h.offset_x).unwrap_or(client_x),
                offset_y: hit.as_ref().map(|h| h.offset_y).unwrap_or(client_y),
                button: btn_num,
                buttons: self.mouse_buttons_mask,
                ctrl_key: mods.ctrl,
                shift_key: mods.shift,
                alt_key: mods.alt,
                pointer_id: Some(1),
                ..Default::default()
            };
            let captured = js.process_pending_pointer_capture(1, &base_init);
            let target = captured
                .or_else(|| hit.as_ref().map(|h| h.node))
                .or_else(|| {
                    if button == MouseButton::Right { js.doc.document_element() } else { None }
                });
            if button == MouseButton::Left {
                effective_left_target = target;
                js.view.sources.interaction.active = target;
            }
            let (ox, oy) = if let Some(cap) = captured
                && let Some(off) = Self::local_offset_for_node(
                    self.layout.as_deref(),
                    self.scroll_x,
                    self.scroll_y,
                    self.zoom,
                    &self.elem_scroll_x,
                    &self.elem_scroll_y,
                    js,
                    cap,
                    client_x,
                    client_y,
                )
            {
                off
            } else {
                (base_init.offset_x, base_init.offset_y)
            };
            let (pointer_cancelled, mouse_cancelled) = self.frames.with_children(js, |js| {
                let pointer_cancelled = dispatch_dom_event(
                    js,
                    target,
                    DomEventInit {
                        event_type: if start {"pointerdown"} else {"pointermove"}.into(),
                        offset_x: ox,
                        offset_y: oy,
                        bubbles: true,
                        cancelable: true,
                        ..base_init.clone()
                    },
                );
                if start { self.pointer.suppress_mouse = pointer_cancelled; }
                let mouse_cancelled = self.pointer.suppress_mouse || dispatch_dom_event(
                    js,
                    target,
                    DomEventInit {
                        event_type: String::from("mousedown"),
                        offset_x: ox,
                        offset_y: oy,
                        bubbles: true,
                        cancelable: true,
                        ..base_init
                    },
                );
                if !pointer_cancelled && !mouse_cancelled && button == MouseButton::Left && !js.focus_changed {
                    let editable_host = if captured.is_none() {
                        hit.as_ref().and_then(|h| {
                            ferrum_js::content_editable::editing_host(js, h.node).or_else(|| {
                                ferrum_js::content_editable::enclosing_editing_host(js, h.node)
                            })
                        })
                    } else {
                        None
                    };
                    let next = if let Some(cap) = captured {
                        std::iter::once(cap)
                            .chain(ferrum_js::forms::composed_ancestors(&js.doc, cap))
                            .find(|&n| {
                                js.doc.as_element(n).is_some_and(|e| {
                                    matches!(e.tag_name.as_str(), "input" | "button" | "select" | "textarea")
                                        || e.get_attr("tabindex").is_some()
                                        || (e.tag_name == "a" && e.get_attr("href").is_some())
                                })
                            })
                    } else {
                        hit.as_ref().and_then(|h| {
                            // A hit on an inherited-disabled control may still
                            // focus its nearest focusable ancestor.
                            let control = h.form_input.filter(|&n| {
                                !ferrum_js::focus::is_actually_disabled(&js.doc, n)
                            });
                            control.or_else(|| {
                                if let Some(host) = editable_host {
                                    // A focusable descendant below the editing
                                    // host may win, but an ancestor wrapper's
                                    // tabindex must not steal focus from it.
                                    return std::iter::once(h.node)
                                        .chain(ferrum_js::forms::composed_ancestors(&js.doc, h.node))
                                        .take_while(|&n| n != host)
                                        .find(|&n| {
                                            js.doc.as_element(n).is_some_and(|e| {
                                                e.get_attr("tabindex").is_some()
                                                    || (e.tag_name == "a"
                                                        && e.get_attr("href").is_some())
                                            })
                                        })
                                        .or(Some(host));
                                }
                                // Walk flat-tree ancestors (assigned slot ->
                                // shadow root -> host) so clicks on shadow
                                // content reach the enclosing host, and a
                                // delegating host focuses its focus delegate.
                                let mut cur = Some(h.node);
                                let mut hops = 0usize;
                                let limit = js.doc.nodes.len().saturating_add(1);
                                while let Some(n) = cur {
                                    hops += 1;
                                    if hops > limit {
                                        break;
                                    }
                                    if let Some(el) = js.doc.as_element(n)
                                        && !ferrum_js::focus::is_actually_disabled(&js.doc, n)
                                    {
                                        if ferrum_js::focus::is_delegating_host(&js.doc, n).is_some()
                                            || el.get_attr("tabindex").is_some()
                                            || matches!(
                                                el.tag_name.as_str(),
                                                "input"
                                                    | "textarea"
                                                    | "select"
                                                    | "button"
                                                    | "summary"
                                            )
                                            || (el.tag_name == "a"
                                                && el.get_attr("href").is_some())
                                            || ferrum_js::content_editable::is_editing_host(
                                                js, n,
                                            )
                                        {
                                            return Some(n);
                                        }
                                    }
                                    cur = js.doc.flat_parent(n);
                                }
                                None
                            })
                        })
                    }
                    .filter(|&n| {
                        js.doc.as_element(n).is_some()
                            && !ferrum_js::focus::is_actually_disabled(&js.doc, n)
                    });
                    let next = next.and_then(|n| {
                        if ferrum_js::focus::is_delegating_host(&js.doc, n).is_some() {
                            // A delegating host is never focused itself:
                            // resolve its focus delegate (editing host click
                            // path included) or report no focus target.
                            ferrum_js::focus::focus_delegate(
                                js,
                                n,
                                ferrum_js::focus::FocusTrigger::Click,
                            )
                        } else {
                            Some(n)
                        }
                    });
                    if editable_host.is_some() {
                        ferrum_js::content_editable::reset_composition(js);
                    }
                    if captured.is_none()
                        && let (Some(id), Some(layout), Some(h)) = (next, &self.layout, &hit)
                        && id == h.node
                        && let Some(el) = js.doc.as_element_mut(id).filter(|e| e.is_text_control())
                        && let Some(pos) = ferrum_layout::text_control_offset(layout, &mut js.fonts, id, el,
                            (h.offset_x, h.offset_y), self.zoom, self.interaction.focused == Some(id))
                    {
                        if el.select_temporal_segment_at_display_offset(pos, self.interaction.focused == Some(id)) {
                            el.selection = None;
                            js.doc.mark_tree_mutated(id);
                        } else {
                            let start = if mods.shift { el.selection_ends().0 } else { pos };
                            let before = el.selection;
                            el.selection = Some((start, pos));
                            if el.selection != before {
                                js.queue_select_event(id);
                            }
                        }
                    }
                    if captured.is_none()
                        && let Some(host) = editable_host
                        && next == Some(host)
                        && let Some(layout) = &self.layout
                    {
                        let page = (
                            (sx - vp_rect.x + self.scroll_x) / self.zoom.max(0.1),
                            (sy - vp_rect.y + self.scroll_y) / self.zoom.max(0.1),
                        );
                        let pos = ferrum_layout::content_editable_offset(
                            layout, &mut js.fonts, &js.doc, host, page, self.zoom,
                        );
                        ferrum_js::content_editable::place_caret(js, host, pos, mods.shift);
                    }
                    input::move_focus(js, next, &mut self.edited_field);
                }
                (pointer_cancelled, mouse_cancelled)
            });
            if !pointer_cancelled
                && !mouse_cancelled
                && button == MouseButton::Left
                && let Some(ctrl_node) = target
                && let Some(el) = js.doc.as_element(ctrl_node)
                && !ferrum_js::forms::disabled(&js.doc, ctrl_node)
            {
                if el.is_range_control() {
                    start_range_node = Some((ctrl_node, el.range_value_string()));
                } else if el.tag_name == "select" {
                    open_select_node = Some(ctrl_node);
                }
            }
            if js.dom_mutated {
                self.layout_deferrable = false;
                self.needs_style_and_layout = true;
            }
            self.bump_paint_epoch();
            self.needs_repaint = true;
        }
        let _ = self.sync_focus_from_js();
        if button == MouseButton::Left {
            self.press_target = effective_left_target;
            self.set_active_node(effective_left_target);
        }

        if let Some((range_id, initial_value)) = start_range_node {
            let thumb_grab = self
                .layout
                .as_ref()
                .zip(self.js.as_ref())
                .and_then(|(layout, js)| {
                    let el = js.doc.as_element(range_id).filter(|e| e.is_range_control())?;
                    let offsets = ScrollAxes { x: &self.elem_scroll_x, y: &self.elem_scroll_y };
                    let (raw_frac, on_thumb) = range_hit_at_point(
                        layout,
                        range_id,
                        el,
                        vp_rect,
                        sx,
                        sy,
                        self.scroll_x,
                        self.scroll_y,
                        self.zoom,
                        Some(&offsets),
                    )?;
                    let cur_frac = el.range_spec().fraction(el.range_value());
                    Some((cur_frac - raw_frac, on_thumb))
                });
            let (grab_offset_frac, changed) = match thumb_grab {
                Some((offset, true)) => (offset, false),
                _ => (0.0, self.update_range_at(0, range_id, vp_rect, sx, sy, 0.0)),
            };
            self.active_range = Some(ActiveRangeDrag {
                realm: 0,
                node: range_id,
                initial_value,
                changed,
                grab_offset_frac,
            });
        } else if let Some(select_id) = open_select_node {
            if self.open_select_popup(select_id) {
                self.popup_open_origin = Some((sx, sy));
            }
        }
        self.harvest_js_telemetry();
    }

    fn refresh_pointer_after_capture_release(
        &mut self,
        vp_rect: Rect,
        sx: f32,
        sy: f32,
        mods: Modifiers,
    ) {
        if vp_rect.contains(sx, sy) {
            let post_hit = self.hit_test(vp_rect, sx, sy);
            let post_frame = self.frame_at(vp_rect, sx, sy).map(|f| f.0);
            self.point(
                pointer::Location { vp: vp_rect, x: sx, y: sy, mods },
                post_hit.as_ref(),
                post_frame,
                false,
            );
        } else {
            self.leave_pointer();
        }
    }

    fn finish_popup_pointer_release(&mut self, vp_rect: Rect, sx: f32, sy: f32, mods: Modifiers) {
        if self.mouse_buttons_mask != 0 {
            return;
        }
        self.pointer.suppress_mouse = false;
        let mut had_capture = false;
        if let Some(js) = &mut self.js {
            let client_x = (sx - vp_rect.x) / self.zoom;
            let client_y = (sy - vp_rect.y) / self.zoom;
            let init = DomEventInit {
                client_x,
                client_y,
                offset_x: client_x,
                offset_y: client_y,
                button: 0,
                buttons: 0,
                ctrl_key: mods.ctrl,
                shift_key: mods.shift,
                alt_key: mods.alt,
                pointer_id: Some(1),
                ..Default::default()
            };
            let captured = js.process_pending_pointer_capture(1, &init);
            js.set_pointer_active(1, true, false);
            if let Some(cap) = captured {
                had_capture = true;
                let (ox, oy) = Self::local_offset_for_node(
                    self.layout.as_deref(),
                    self.scroll_x,
                    self.scroll_y,
                    self.zoom,
                    &self.elem_scroll_x,
                    &self.elem_scroll_y,
                    js,
                    cap,
                    client_x,
                    client_y,
                )
                .unwrap_or((client_x, client_y));
                let cap_init = DomEventInit {
                    offset_x: ox,
                    offset_y: oy,
                    ..init.clone()
                };
                let _ = dispatch_dom_event(
                    js,
                    Some(cap),
                    DomEventInit {
                        event_type: String::from("pointerup"),
                        cancelable: true,
                        bubbles: true,
                        ..cap_init.clone()
                    },
                );
                js.implicit_release_pointer_capture(1, &cap_init);
            }
            js.set_pointer_active(1, vp_rect.contains(sx, sy), false);
        }
        if had_capture {
            self.refresh_pointer_after_capture_release(vp_rect, sx, sy, mods);
        }
    }

    pub fn handle_mouse_up(
        &mut self,
        vp_rect: Rect,
        button: MouseButton,
        sx: f32,
        sy: f32,
        mods: Modifiers,
        storage: &mut BrowserStorage,
    ) -> TabAction {
        self.release_mouse(vp_rect, button, sx, sy, mods, storage, None)
    }

    pub(crate) fn release_mouse(
        &mut self,
        vp_rect: Rect,
        button: MouseButton,
        sx: f32,
        sy: f32,
        mods: Modifiers,
        storage: &mut BrowserStorage,
        menu: Option<u64>,
    ) -> TabAction {
        if let Some(w) = &self.worker {
            if button==MouseButton::Left && w.retry_hit(vp_rect,sx,sy){
                self.reload(storage);
                return TabAction::TitleOrUrlChanged;
            }
            w.post(Command::MouseUp(vp_rect,button,sx,sy,mods,menu));
            return TabAction::None;
        }
        let open_origin = self.popup_open_origin.take();
        if std::mem::take(&mut self.popup_click_consumed) {
            let bit = match button {
                MouseButton::Left => 1,
                MouseButton::Right => 2,
                MouseButton::Middle => 4,
            };
            self.mouse_buttons_mask &= !bit;
            self.press_target = None;
            self.set_active_node(None);
            self.selecting_text = false;
            self.finish_popup_pointer_release(vp_rect, sx, sy, mods);
            return TabAction::None;
        }
        if button == MouseButton::Left
            && self.select_popup.is_some()
            && self.sync_select_popup()
            && open_origin.is_none_or(|(ox, oy)| (sx - ox).hypot(sy - oy) > 2.0)
        {
            let mut popup_hit: Option<(NodeId, Option<NodeId>)> = None;
            let mut inside_popup = false;
            if let Some(geom) = self.active_select_popup_geometry(vp_rect)
                && geom.popup_rect.contains(sx, sy)
                && let Some(popup) = &self.select_popup
            {
                inside_popup = true;
                let opt = select_popup_hit_item(&geom, popup, sx, sy)
                    .and_then(|idx| popup.items.get(idx))
                    .filter(|it| !it.disabled)
                    .and_then(|it| it.option_node);
                popup_hit = Some((popup.select_node, opt));
            }
            if inside_popup {
                self.mouse_buttons_mask &= !1;
                self.press_target = None;
                self.set_active_node(None);
                self.selecting_text = false;
                self.finish_popup_pointer_release(vp_rect, sx, sy, mods);
                if let Some((select_id, Some(opt_id))) = popup_hit {
                    self.select_popup = None;
                    self.commit_select_option(select_id, opt_id);
                }
                return TabAction::None;
            }
        }
        if let Some(id) = self.frames.pressed.take() {
            self.needs_repaint = true;
            let direct = self
                .frame_at(vp_rect, sx, sy)
                .filter(|(hit, _, _, _)| *hit == id)
                .map(|(_, vp, x, y)| (vp, x, y));
            let target = direct.or_else(|| {
                self.frames
                    .child_is_capturing(id)
                    .then(|| self.frame_coords(id, vp_rect, sx, sy))
                    .flatten()
            });
            if let Some((vp, x, y)) = target {
                if self.frames.is_visual_mirror(id) {
                    let action = self.mirror_mouse_up(
                        id, vp_rect, sx, sy, vp, button, x, y, mods, storage, menu,
                    );
                    if self.mouse_buttons_mask != 0 || self.active_range.is_some() {
                        self.frames.pressed = Some(id);
                    }
                    if let TabAction::OpenNewTab(req) = action
                        && self.is_allowed_open_target(&req.url)
                    {
                        return TabAction::OpenNewTab(req);
                    }
                    return TabAction::None;
                }
                let (allows_top_uncond, allows_top_activated) = self.child_top_nav_policy(id);
                let (action, reply, keep_pressed, child_opened, child_ops, child_meta) =
                    self.in_frame(id, |child| {
                        let action = child.release_mouse(vp, button, x, y, mods, storage, menu);
                        let keep = child.mouse_buttons_mask != 0 || child.is_capturing_pointer();
                        let opened = child.opened_by_page();
                        let ops = child.take_popup_ops();
                        let meta = (
                            child.frames.context.as_ref().is_some_and(|c| c.opaque),
                            child.effective_origin(),
                        );
                        (action, child.context_reply.take(), keep, opened, ops, meta)
                    });
                if keep_pressed {
                    self.frames.pressed = Some(id);
                }
                if let Some(mut reply) = reply {
                    // Child NodeIds have no meaning in the outer inspector.
                    reply.node = Some(id.0);
                    self.context_reply = Some(reply);
                }
                let issuing_gen = self.nav_generation;
                for (_, req, focus) in child_opened {
                    if self.try_resolve_child_named_open(
                        child_meta.0,
                        &child_meta.1,
                        allows_top_uncond,
                        allows_top_activated,
                        &req,
                        req.allow_create,
                        storage,
                    ) {
                        continue;
                    }
                    if self.is_allowed_open_target(&req.url) && self.pending_open_tabs.len() < 8 {
                        self.pending_open_tabs.push_back((issuing_gen, req, focus));
                    }
                }
                for (_, seq, op) in child_ops {
                    let _ = ferrum_js::enqueue_tagged_popup_op(
                        &mut self.pending_popup_ops,
                        issuing_gen,
                        seq,
                        op,
                        64,
                    );
                }
                if let TabAction::OpenNewTab(req) = action {
                    if self.try_resolve_child_named_open(
                        child_meta.0,
                        &child_meta.1,
                        allows_top_uncond,
                        allows_top_activated,
                        &req,
                        true,
                        storage,
                    ) {
                        return TabAction::TitleOrUrlChanged;
                    }
                    if self.is_allowed_open_target(&req.url) {
                        return TabAction::OpenNewTab(req);
                    }
                }
            } else if self.frames.is_visual_mirror(id) {
                let mut finished_range = if button == MouseButton::Left {
                    self.active_range.take()
                } else {
                    None
                };
                if let Some(mut drag) = finished_range {
                    if self.update_range_at(
                        drag.realm,
                        drag.node,
                        vp_rect,
                        sx,
                        sy,
                        drag.grab_offset_frac,
                    ) {
                        drag.changed = true;
                    }
                    finished_range = Some(drag);
                }
                let handled = self
                    .js
                    .as_ref()
                    .and_then(|js| js.pointer_capture_realm(1))
                    .filter(|&(r, _)| r != 0)
                    .is_some_and(|(cap_realm, _)| {
                        self.mirror_captured_pointer_up(cap_realm, button, vp_rect, sx, sy, mods)
                    });
                if !handled {
                    let bit = match button {
                        MouseButton::Left => 1,
                        MouseButton::Right => 2,
                        MouseButton::Middle => 4,
                    };
                    self.mouse_buttons_mask &= !bit;
                    if self.mouse_buttons_mask == 0 {
                        self.frames.mirror_press = None;
                        self.frames.mirror_pointer.suppress_mouse = false;
                    }
                    if button == MouseButton::Left {
                        self.set_mirror_active_node(None);
                    }
                    if let Some(js) = &mut self.js {
                        js.set_pointer_active(1, vp_rect.contains(sx, sy), self.mouse_buttons_mask != 0);
                    }
                }
                if let Some(serial) = menu
                    && button == MouseButton::Right
                {
                    self.context_reply = Some(ContextReply {
                        serial,
                        allowed: false,
                        node: Some(id.0),
                        link: None,
                    });
                }
                if let Some(drag) = finished_range {
                    self.finish_range_drag_change(drag);
                }
                if handled && self.mouse_buttons_mask == 0 {
                    self.refresh_pointer_after_capture_release(vp_rect, sx, sy, mods);
                }
                if self.mouse_buttons_mask != 0 || self.active_range.is_some() {
                    self.frames.pressed = Some(id);
                }
                return TabAction::None;
            } else if self.frames.has_child(id) {
                self.child(id).cancel_pointer_drag();
            }
            return TabAction::None;
        }
        if let Some((cap_realm, _)) = self
            .js
            .as_ref()
            .and_then(|js| js.pointer_capture_realm(1))
            .filter(|&(r, _)| r != 0)
            && self.mirror_captured_pointer_up(cap_realm, button, vp_rect, sx, sy, mods)
        {
            return TabAction::None;
        }
        let bit = match button {
            MouseButton::Left => 1,
            MouseButton::Right => 2,
            MouseButton::Middle => 4,
        };
        let has_capture = self.js.as_ref().is_some_and(|js| js.has_any_pointer_capture(1));
        let hit = self.hit_test(vp_rect, sx, sy);
        if vp_rect.contains(sx,sy) {
            self.point(pointer::Location {vp: vp_rect, x: sx, y: sy, mods}, hit.as_ref(), None, false);
        } else if !has_capture {
            self.leave_pointer();
        }
        let pressed = self.mouse_buttons_mask & bit != 0;
        self.mouse_buttons_mask &= !bit;
        let release = self.mouse_buttons_mask == 0;
        let suppress_mouse = self.pointer.suppress_mouse;
        if release { self.pointer.suppress_mouse = false; }
        let press_target = if button == MouseButton::Left {
            self.press_target.take()
        } else {
            self.press_target
        };
        let mut finished_range = None;
        if button == MouseButton::Left {
            self.set_active_node(None);
            self.selecting_text = false;
            self.end_mirror_selecting();
            finished_range = self.active_range.take();
        }
        if let Some(mut drag) = finished_range {
            if self.update_range_at(
                drag.realm,
                drag.node,
                vp_rect,
                sx,
                sy,
                drag.grab_offset_frac,
            ) {
                drag.changed = true;
            }
            finished_range = Some(drag);
        }

        let mut default_prevented = !pressed;
        let mut resolved_click_target: Option<NodeId> = None;
        let mut captured_release_target: Option<NodeId> = None;
        let right_click = pressed && button == MouseButton::Right && vp_rect.contains(sx, sy);
        let mut allow_menu = right_click;

        if let Some(js) = &mut self.js {
            let client_x = (sx - vp_rect.x) / self.zoom;
            let client_y = (sy - vp_rect.y) / self.zoom;
            let btn_num = match button {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
            };
            let base_ox = hit.as_ref().map(|h| h.offset_x).unwrap_or(client_x);
            let base_oy = hit.as_ref().map(|h| h.offset_y).unwrap_or(client_y);
            let base_init = DomEventInit {
                client_x,
                client_y,
                offset_x: base_ox,
                offset_y: base_oy,
                button: btn_num,
                buttons: self.mouse_buttons_mask,
                ctrl_key: mods.ctrl,
                shift_key: mods.shift,
                alt_key: mods.alt,
                pointer_id: Some(1),
                ..Default::default()
            };
            let captured = js.process_pending_pointer_capture(1, &base_init);
            captured_release_target = captured;
            let target = captured
                .or_else(|| hit.as_ref().map(|h| h.node))
                .or_else(|| {
                    if right_click { js.doc.document_element() } else { None }
                });
            let (ox, oy) = if let Some(cap) = captured
                && let Some(off) = Self::local_offset_for_node(
                    self.layout.as_deref(),
                    self.scroll_x,
                    self.scroll_y,
                    self.zoom,
                    &self.elem_scroll_x,
                    &self.elem_scroll_y,
                    js,
                    cap,
                    client_x,
                    client_y,
                )
            {
                off
            } else {
                (base_ox, base_oy)
            };

            if release {
                // Clear active-buttons state before dispatching pointerup/mouseup/lostpointercapture
                // so handlers cannot re-establish pointer capture after release.
                js.set_pointer_active(1, true, false);
            }
            self.frames.with_children(js, |js| {
                let _ = dispatch_dom_event(
                    js,
                    target,
                    DomEventInit {
                        event_type: if release {"pointerup"} else {"pointermove"}.into(),
                        cancelable: true,
                        offset_x: ox,
                        offset_y: oy,
                        bubbles: true,
                        ..base_init.clone()
                    },
                );
                let _ = !suppress_mouse && dispatch_dom_event(
                    js,
                    target,
                    DomEventInit {
                        event_type: String::from("mouseup"),
                        cancelable: true,
                        offset_x: ox,
                        offset_y: oy,
                        bubbles: true,
                        ..base_init.clone()
                    },
                );
                if release {
                    let release_init = DomEventInit {
                        offset_x: ox,
                        offset_y: oy,
                        ..base_init
                    };
                    js.implicit_release_pointer_capture(1, &release_init);
                    js.set_pointer_active(1, vp_rect.contains(sx, sy), false);
                }

                if let Some(drag) = finished_range {
                    let final_changed = drag.changed
                        || js
                            .doc
                            .as_element(drag.node)
                            .is_some_and(|e| e.range_value_string() != drag.initial_value);
                    if final_changed {
                        dispatch_dom_event(
                            js,
                            Some(drag.node),
                            DomEventInit {
                                event_type: String::from("change"),
                                bubbles: true,
                                cancelable: false,
                                ..Default::default()
                            },
                        );
                    }
                }

                // On Windows the context menu follows mouseup. It is cancelled
                // independently of the mouse compatibility events. A right
                // click grants no media, clipboard or fullscreen activation.
                if right_click {
                    allow_menu = !dispatch_dom_event(js, target, DomEventInit {
                        event_type: "contextmenu".into(),
                        client_x,
                        client_y,
                        offset_x: ox,
                        offset_y: oy,
                        button: 2,
                        buttons: self.mouse_buttons_mask,
                        ctrl_key: mods.ctrl,
                        shift_key: mods.shift,
                        alt_key: mods.alt,
                        bubbles: true,
                        cancelable: true,
                        ..Default::default()
                    }) && js.pending_navigation.is_none() && js.pending_form.is_none();
                }

                if !default_prevented && button == MouseButton::Left && self.selected_text.is_empty() {
                    resolved_click_target = if let Some(cap) = captured {
                        js.doc.as_element(cap).map(|_| cap)
                    } else {
                        let up_node = hit.as_ref().map(|h| h.node);
                        match (press_target, up_node) {
                            (Some(down), Some(up)) => {
                                Self::lowest_common_inclusive_ancestor(&js.doc, down, up)
                            }
                            _ => None,
                        }
                    };
                    if let Some(id) = resolved_click_target {
                        let (cx, cy) = if Some(id) != hit.as_ref().map(|h| h.node)
                            && let Some(off) = Self::local_offset_for_node(
                                self.layout.as_deref(),
                                self.scroll_x,
                                self.scroll_y,
                                self.zoom,
                                &self.elem_scroll_x,
                                &self.elem_scroll_y,
                                js,
                                id,
                                client_x,
                                client_y,
                            )
                        {
                            off
                        } else {
                            (ox, oy)
                        };
                        default_prevented = ferrum_js::forms::click(
                            js,
                            id,
                            DomEventInit {
                                client_x,
                                client_y,
                                offset_x: cx,
                                offset_y: cy,
                                button: 0,
                                buttons: self.mouse_buttons_mask,
                                ctrl_key: mods.ctrl,
                                shift_key: mods.shift,
                                alt_key: mods.alt,
                                bubbles: true,
                                ..Default::default()
                            },
                        );
                    } else {
                        default_prevented = true;
                    }
                }

                if !default_prevented && button == MouseButton::Left
                    && let Some(ref h) = hit
                    && resolved_click_target == Some(h.node)
                    && let Some(media) = h.media_action
                {
                    input::move_focus(js, Some(h.node), &mut self.edited_field);
                    js.media_action(h.node,media);
                    default_prevented = true;
                }
            });
            if js.dom_mutated {
                self.layout_deferrable = false;
                self.needs_style_and_layout = true;
            }
            self.bump_paint_epoch();
            self.needs_repaint = true;
        }
        let _ = self.sync_focus_from_js();
        self.harvest_js_telemetry();
        if release && has_capture {
            self.refresh_pointer_after_capture_release(vp_rect, sx, sy, mods);
        }

        if let Some(serial) = menu && button == MouseButton::Right {
            self.context_reply = Some(ContextReply {
                serial,
                allowed: allow_menu,
                node: hit.as_ref().map(|h| h.node.0),
                link: hit.as_ref().and_then(|h| h.link_href.as_deref())
                    .and_then(|href| self.resolve_base_url.join(href).ok())
                    .map(|u| u.to_string())
                    .filter(|s| s.len() <= 64 * 1024),
            });
        }
        if default_prevented || !self.selected_text.is_empty() {
            self.drain_js_popup_queues(true);
            if default_prevented
                && self.selected_text.is_empty()
                && self
                    .pending_open_tabs
                    .front()
                    .is_some_and(|(gen_id, _, _)| *gen_id == self.nav_generation)
                && let Some((_, open_req, _)) = self.pending_open_tabs.pop_front()
            {
                return TabAction::OpenNewTab(open_req);
            }
            return TabAction::None;
        }

        let anchor_for = |start_node: Option<NodeId>| -> (Option<NodeId>, Option<String>) {
            start_node
                .and_then(|cid| {
                    let doc = self.doc()?;
                    std::iter::once(cid)
                        .chain(ferrum_js::forms::composed_ancestors(doc, cid))
                        .find_map(|nid| {
                            let el = doc.as_element(nid)?;
                            if el.tag_name == "a" {
                                let href =
                                    el.get_attr("href").or_else(|| el.get_attr("xlink:href"))?;
                                Some((nid, href.to_owned()))
                            } else {
                                None
                            }
                        })
                })
                .map_or((None, None), |(n, h)| (Some(n), Some(h)))
        };
        let (link_node, link_href) = if button == MouseButton::Left {
            anchor_for(resolved_click_target)
        } else if captured_release_target.is_some() {
            anchor_for(captured_release_target)
        } else {
            hit.as_ref()
                .map_or((None, None), |h| (h.link_node, h.link_href.clone()))
        };

        if (button == MouseButton::Middle || (button == MouseButton::Left && mods.ctrl))
            && let Some(href) = &link_href
            && let Ok(target_url) = self.resolve_base_url.join(href)
            && self.url.allows_navigation_to(&target_url)
            && target_url.scheme != "javascript"
        {
            self.drain_js_popup_queues(true);
            return TabAction::OpenNewTab(self.build_anchor_open_request(
                link_node,
                target_url,
                None,
                false,
            ));
        }

        if button == MouseButton::Left {
            if let Some(target_id) = resolved_click_target.or_else(|| hit.as_ref().map(|h| h.node))
                && self.request_preferences(target_id)
            {
                self.drain_js_popup_queues(true);
                return TabAction::None;
            }
            if let Some(href) = &link_href
                && let Ok(target_url) = self.resolve_base_url.join(href)
                && self.url.allows_navigation_to(&target_url)
            {
                self.interaction.visited_hrefs.insert(href.clone());
                let anchor_target = link_node
                    .and_then(|id| self.doc()?.as_element(id))
                    .and_then(|el| el.get_attr("target"))
                    .map(|s| s.trim().to_owned())
                    .unwrap_or_default();
                let has_noopener = link_node
                    .and_then(|id| self.doc()?.as_element(id))
                    .and_then(|el| el.get_attr("rel"))
                    .is_some_and(|v| {
                        v.split_ascii_whitespace().any(|tok| {
                            tok.eq_ignore_ascii_case("noopener")
                                || tok.eq_ignore_ascii_case("noreferrer")
                        })
                    });
                let is_self_name = !has_noopener
                    && !anchor_target.is_empty()
                    && !anchor_target.eq_ignore_ascii_case("_blank")
                    && self
                        .js
                        .as_ref()
                        .is_some_and(|js| js.window_name_matches(0, &anchor_target));
                let is_named_target = !anchor_target.is_empty()
                    && !is_self_name
                    && !anchor_target.eq_ignore_ascii_case("_blank")
                    && !anchor_target.eq_ignore_ascii_case("_self")
                    && !anchor_target.eq_ignore_ascii_case("_top")
                    && !anchor_target.eq_ignore_ascii_case("_parent");
                let open_req = self.build_anchor_open_request(
                    link_node,
                    target_url.clone(),
                    is_named_target.then(|| anchor_target.clone()),
                    anchor_target.eq_ignore_ascii_case("_blank"),
                );
                if is_named_target
                    && !has_noopener
                    && self.js.as_mut().is_some_and(|js| {
                        js.navigate_named_iframe(
                            0,
                            &anchor_target,
                            target_url.clone(),
                            open_req.referrer_policy,
                        )
                    })
                {
                    self.drain_js_popup_queues(true);
                    self.needs_style_and_layout = true;
                    self.needs_repaint = true;
                    return TabAction::None;
                }
                let opens_new_tab = anchor_target.eq_ignore_ascii_case("_blank") || is_named_target;
                if opens_new_tab && matches!(target_url.scheme.as_str(), "http" | "https") {
                    self.drain_js_popup_queues(true);
                    if self.popup_sandbox.is_none_or(|sb| sb.allow_popups) {
                        return TabAction::OpenNewTab(open_req);
                    }
                    return TabAction::None;
                }
                let request = open_req.into_http_request();
                self.drain_js_popup_queues(true);
                self.send_request(request, true, storage);
                return TabAction::TitleOrUrlChanged;
            }

            if let Some(request) = self.js.as_mut().and_then(|js| js.pending_form.take()) {
                self.drain_js_popup_queues(true);
                self.send_request(request, true, storage);
                return TabAction::TitleOrUrlChanged;
            }

            self.drain_js_popup_queues(true);
            if self
                .pending_open_tabs
                .front()
                .is_some_and(|(gen_id, _, _)| *gen_id == self.nav_generation)
                && let Some((_, open_req, _)) = self.pending_open_tabs.pop_front()
            {
                return TabAction::OpenNewTab(open_req);
            }
        } else {
            self.drain_js_popup_queues(true);
        }

        TabAction::None
    }

    pub fn eval_console_repl(&mut self, expr: &str) {
        if let Some(w) = &self.worker {
            let expr=expr.to_owned();
            w.post(Command::Console(expr));
            return;
        }
        let Some(js) = &mut self.js else {
            return;
        };
        js.push_console_entry(ConsoleEntry {
            level: LogLevel::Info,
            text: format!("> {expr}"),
        });
        if let Ok(val) = js.eval_script(expr) {
            let formatted = js.format_console_val(&val, 0);
            js.push_console_entry(ConsoleEntry {
                level: LogLevel::Log,
                text: format!("<- {formatted}"),
            });
            if js.dom_mutated {
                self.needs_style_and_layout = true;
            }
        }
        self.drain_js_transfers();
        self.harvest_js_telemetry();
        self.needs_repaint = true;
    }

    #[inline]
    fn stylesheets_use_hover(&self) -> bool {
        self.has_hover_rules
    }

    fn compute_stylesheets_use_hover(stylesheets: &[(usize, Rc<Stylesheet>)]) -> bool {
        stylesheets.iter().any(|(_, sheet)| sheet.uses_hover())
    }
}

/// Computes conservative CSS-pixel ink outsets `[left, top, right, bottom]` around
/// an element's border box covering outer `box-shadow`s, `outline`, `text-shadow`,
/// and anti-aliasing seams for localized partial repaints.
fn style_ink_outset(st: &ComputedStyle) -> [f32; 4] {
    let mut out = [6.0f32; 4];
    if st.outline_visible && !st.outline_none {
        let m = st.outline_width.max(0.0) + st.outline_offset.max(0.0) + 4.0;
        for v in &mut out {
            *v = (*v).max(m);
        }
    }
    for sh in &st.box_shadows {
        if sh.inset || sh.color.a == 0 {
            continue;
        }
        let reach = sh.spread + sh.blur.max(0.5) * 1.6 + 4.0;
        out[0] = out[0].max((-sh.offset_x + reach).max(0.0));
        out[1] = out[1].max((-sh.offset_y + reach).max(0.0));
        out[2] = out[2].max((sh.offset_x + reach).max(0.0));
        out[3] = out[3].max((sh.offset_y + reach).max(0.0));
    }
    if let Some((ox, oy, col)) = st.text_shadow
        && col.a > 0
    {
        out[0] = out[0].max((-ox + 6.0).max(0.0));
        out[1] = out[1].max((-oy + 6.0).max(0.0));
        out[2] = out[2].max((ox + 6.0).max(0.0));
        out[3] = out[3].max((oy + 6.0).max(0.0));
    }
    out
}

/// Paints `dirty_rects` using a single `layout.placements(...)` pass, and when the total
/// repainted pixel area exceeds `PARALLEL_BAND_MIN_PIXELS`, records a thread-safe
/// `PaintDisplayList` and rasterizes disjoint horizontal bands in parallel across `TabPool`.
fn paint_webpage_rects_fast(
    sprites: Option<&ferrum_image::svg::SvgSprites>,
    painter: &mut Painter,
    fonts: &mut FontSystem,
    params: PaintWebpageParams<'_>,
    dirty_rects: &[Rect],
) {
    const PARALLEL_BAND_MIN_PIXELS: usize = 360_000;
    let vp = params.viewport_rect;
    let pw = painter.width as i32;
    let ph = painter.height as i32;
    let mut min_y0 = ph;
    let mut max_y1 = 0i32;
    let mut total_area = 0usize;
    let mut full_width_exact = dirty_rects.len() == 1
        && vp.x == 0.0
        && vp.width == pw as f32
        && vp.y.fract() == 0.0
        && vp.height.fract() == 0.0;
    for dr in dirty_rects {
        let cx0 = vp.x.max(dr.x).max(0.0);
        let cy0 = vp.y.max(dr.y).max(0.0);
        let cx1 = (vp.x + vp.width).min(dr.x + dr.width).min(pw as f32);
        let cy1 = (vp.y + vp.height).min(dr.y + dr.height).min(ph as f32);
        if cx1 > cx0 && cy1 > cy0 {
            let iy0 = (cy0.floor() as i32).clamp(0, ph);
            let iy1 = (cy1.ceil() as i32).clamp(iy0, ph);
            let ix0 = (cx0.floor() as i32).clamp(0, pw);
            let ix1 = (cx1.ceil() as i32).clamp(ix0, pw);
            min_y0 = min_y0.min(iy0);
            max_y1 = max_y1.max(iy1);
            total_area =
                total_area.saturating_add(((ix1 - ix0) as usize) * ((iy1 - iy0) as usize));
            if cx0 != 0.0 || cx1 != pw as f32 || cy0 != iy0 as f32 || cy1 != iy1 as f32 {
                full_width_exact = false;
            }
        } else {
            full_width_exact = false;
        }
    }

    if total_area >= PARALLEL_BAND_MIN_PIXELS
        && max_y1 - min_y0 >= 32
        && pw > 0
        && params.doc.nodes.len() >= 24
    {
        painter.begin_recording();
        paint_dirty_rects_with_sprites(sprites, painter, fonts, params, dirty_rects);
        if let Some(list) = painter.finish_recording() {
            let stride = pw as usize;
            let width = painter.width;
            let preserve_backdrop = !full_width_exact;
            let slice =
                &mut painter.pixels[(min_y0 as usize) * stride..(max_y1 as usize) * stride];
            if list.op_count() < 24 {
                list.replay_band(min_y0, slice, width, preserve_backdrop);
            } else {
                pool::TabPool::raster().parallel_bands_mut(
                    slice,
                    stride,
                    PARALLEL_BAND_MIN_PIXELS / 2,
                    |row_off, band_pixels| {
                        list.replay_band(
                            min_y0 + row_off as i32,
                            band_pixels,
                            width,
                            preserve_backdrop,
                        );
                    },
                );
            }
        }
    } else {
        paint_dirty_rects_with_sprites(sprites, painter, fonts, params, dirty_rects);
    }
}

/// Extracts a document-local `#id` fragment from an SVG attribute/CSS value
/// (`#id`, `url(#id)`, `url('#id')`, or `url("#id")`).
fn extract_svg_fragment(raw: &str) -> Option<&str> {
    let s = raw.trim();
    if let Some(frag) = s.strip_prefix('#') {
        let frag = frag.trim();
        return (!frag.is_empty()).then_some(frag);
    }
    let idx = s.to_ascii_lowercase().find("url(")?;
    let rest = s[idx + 4..].trim_start();
    let end = rest.find(')')?;
    let inner = rest[..end].trim().trim_matches(|c| c == '"' || c == '\'').trim();
    let frag = inner.strip_prefix('#')?.trim();
    (!frag.is_empty()).then_some(frag)
}

/// Computes a fast deterministic fingerprint over an inline `<svg>` element's
/// DOM subtree, attributes, inline `<use>`/`fill`/`stroke`/`clip-path`/`filter`/`mask`
/// resource dependencies, and computed vector/typography styles so `svg_cache`
/// only evicts SVGs that actually mutated. Returns `None` when the SVG exceeds
/// traversal/text budgets, contains a `<foreignObject>`, or references a resource
/// that cannot be resolved in the light DOM.
fn svg_subtree_fingerprint(
    doc: &Document,
    styles: &HashMap<NodeId, ComputedStyle>,
    root: NodeId,
) -> Option<u64> {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, v: u64| {
        *h ^= v;
        *h = h.wrapping_mul(0x1000_0000_01b3);
    };
    let mut stack = vec![root];
    let mut seen: HashSet<NodeId> = HashSet::new();
    seen.insert(root);
    let mut visited = 0usize;
    let in_light_dom = doc.tree_root(root) == doc.root();
    let push_ref = |frag: &str,
                    doc: &Document,
                    seen: &mut HashSet<NodeId>,
                    stack: &mut Vec<NodeId>|
     -> bool {
        if !in_light_dom {
            // Inside a shadow tree `doc.get_element_by_id` cannot resolve
            // tree-scoped SVG IDs; conservatively signal eviction.
            return false;
        }
        if let Some(target) = doc.get_element_by_id(frag) {
            if !doc
                .as_element(target)
                .is_some_and(|e| e.namespace == ferrum_html::Namespace::Svg)
            {
                // `InlineSvg` resolves only SVG-namespace elements; if an HTML
                // element shares the ID earlier in tree order, bail conservatively.
                return false;
            }
            if seen.insert(target) {
                stack.push(target);
            }
            true
        } else {
            true
        }
    };
    while let Some(nid) = stack.pop() {
        visited += 1;
        if visited > 512 {
            // Traversal truncated: cannot prove omitted descendants are unchanged.
            return None;
        }
        let Some(node) = doc.nodes.get(nid.0) else {
            mix(&mut h, 0);
            continue;
        };
        mix(&mut h, nid.0 as u64);
        match &node.kind {
            ferrum_html::NodeKind::Element(el) => {
                if el.tag_name.eq_ignore_ascii_case("foreignobject") {
                    return None;
                }
                mix(&mut h, el.attribute_generation);
                mix(&mut h, el.tag_name.len() as u64);
                for b in el.tag_name.bytes() {
                    mix(&mut h, u64::from(b));
                }
                for (k, v) in &el.attributes {
                    if k.eq_ignore_ascii_case("href")
                        || k.eq_ignore_ascii_case("xlink:href")
                        || k.eq_ignore_ascii_case("fill")
                        || k.eq_ignore_ascii_case("stroke")
                        || k.eq_ignore_ascii_case("clip-path")
                        || k.eq_ignore_ascii_case("filter")
                        || k.eq_ignore_ascii_case("mask")
                    {
                        if let Some(frag) = extract_svg_fragment(v)
                            && !push_ref(frag, doc, &mut seen, &mut stack)
                        {
                            return None;
                        }
                    } else if k.eq_ignore_ascii_case("style") {
                        for decl in v.split(';') {
                            if let Some((prop, val)) = decl.split_once(':') {
                                let p = prop.trim();
                                if (p.eq_ignore_ascii_case("fill")
                                    || p.eq_ignore_ascii_case("stroke")
                                    || p.eq_ignore_ascii_case("clip-path")
                                    || p.eq_ignore_ascii_case("filter")
                                    || p.eq_ignore_ascii_case("mask"))
                                    && let Some(frag) = extract_svg_fragment(val)
                                    && !push_ref(frag, doc, &mut seen, &mut stack)
                                {
                                    return None;
                                }
                            }
                        }
                    }
                }
            }
            ferrum_html::NodeKind::Text(t) => {
                if t.len() > 4096 {
                    return None;
                }
                mix(&mut h, t.len() as u64);
                for b in t.bytes() {
                    mix(&mut h, u64::from(b));
                }
            }
            _ => {}
        }
        if let Some(st) = styles.get(&nid) {
            mix(&mut h, 1);
            let mix_str = |h: &mut u64, s: Option<&str>| {
                if let Some(s) = s {
                    mix(h, s.len() as u64 + 1);
                    for b in s.bytes() {
                        mix(h, u64::from(b));
                    }
                } else {
                    mix(h, 0);
                }
            };
            let mix_opt_f32 = |h: &mut u64, v: Option<f32>| {
                if let Some(f) = v {
                    mix(h, 1);
                    mix(h, u64::from(f.to_bits()));
                } else {
                    mix(h, 0);
                }
            };
            if let Some(vec_st) = &st.vector {
                for url in [vec_st.fill_url.as_deref(), vec_st.stroke_url.as_deref()]
                    .into_iter()
                    .flatten()
                {
                    if let Some(frag) = extract_svg_fragment(url)
                        && !push_ref(frag, doc, &mut seen, &mut stack)
                    {
                        return None;
                    }
                }
            }
            if let Some(mask_u) = st.mask_image_url.as_deref()
                && let Some(frag) = extract_svg_fragment(mask_u)
                && !push_ref(frag, doc, &mut seen, &mut stack)
            {
                return None;
            }
            mix_str(&mut h, st.mask_image_url.as_deref());
            mix(&mut h, u64::from(st.has_clip_path));
            if let Some(cp) = st.clip_path.as_deref() {
                mix(&mut h, 1);
                let dbg = format!("{cp:?}");
                mix(&mut h, dbg.len() as u64);
                for b in dbg.bytes() {
                    mix(&mut h, u64::from(b));
                }
            } else {
                mix(&mut h, 0);
            }
            let mix_length = |h: &mut u64, len: &ferrum_css::LengthVal| match len {
                ferrum_css::LengthVal::Ch { count, fallback } => {
                    mix(h, 7);
                    mix(h, u64::from(count.to_bits()));
                    mix(h, u64::from(fallback.to_bits()));
                }
                ferrum_css::LengthVal::Auto => mix(h, 1),
                ferrum_css::LengthVal::None => mix(h, 2),
                ferrum_css::LengthVal::Px(px) => {
                    mix(h, 3);
                    mix(h, u64::from(px.to_bits()));
                }
                ferrum_css::LengthVal::Percent(p) => {
                    mix(h, 4);
                    mix(h, u64::from(p.to_bits()));
                }
                ferrum_css::LengthVal::Calc { px, percent } => {
                    mix(h, 5);
                    mix(h, u64::from(px.to_bits()));
                    mix(h, u64::from(percent.to_bits()));
                }
                ferrum_css::LengthVal::Math(expr) => {
                    mix(h, 6);
                    let dbg = format!("{expr:?}");
                    mix(h, dbg.len() as u64);
                    for b in dbg.bytes() {
                        mix(h, u64::from(b));
                    }
                }
            };
            mix(&mut h, st.display as u64);
            mix(&mut h, u64::from(st.visibility_hidden));
            mix(&mut h, u64::from(st.overflow_hidden));
            mix(&mut h, u64::from(st.opacity.to_bits()));
            mix(&mut h, u64::from(st.dark_color_scheme));
            mix_length(&mut h, &st.width);
            mix_length(&mut h, &st.height);
            mix(
                &mut h,
                u64::from(u32::from_le_bytes(st.background_color.to_rgba_array())),
            );
            if let Some(f) = &st.filters {
                mix(&mut h, 1);
                let dbg = format!("{f:?}");
                mix(&mut h, dbg.len() as u64);
                for b in dbg.bytes() {
                    mix(&mut h, u64::from(b));
                }
            } else {
                mix(&mut h, 0);
            }
            mix(&mut h, u64::from(st.font_size.to_bits()));
            mix(&mut h, u64::from(st.font_weight));
            mix(&mut h, u64::from(st.italic));
            mix(&mut h, st.font_family.len() as u64);
            for b in st.font_family.bytes() {
                mix(&mut h, u64::from(b));
            }
            mix(&mut h, u64::from(st.pointer_events_none));
            mix(&mut h, st.pointer_events.map_or(0, |pe| (pe as u64) + 1));
            mix(&mut h, u64::from(st.transforms.active()));
            if st.transforms.active() {
                // Sample at two independent reference boxes so `px` vs `%`
                // translations/origins can never collide.
                for (bw, bh) in [(100.0, 100.0), (237.0, 319.0)] {
                    let m = st.transforms.resolve(bw, bh);
                    mix(&mut h, u64::from(m.a.to_bits()));
                    mix(&mut h, u64::from(m.b.to_bits()));
                    mix(&mut h, u64::from(m.c.to_bits()));
                    mix(&mut h, u64::from(m.d.to_bits()));
                    mix(&mut h, u64::from(m.e.to_bits()));
                    mix(&mut h, u64::from(m.f.to_bits()));
                    let (px, py) = st.transforms.pivot(bw, bh);
                    mix(&mut h, u64::from(px.to_bits()));
                    mix(&mut h, u64::from(py.to_bits()));
                }
            }
            if nid != root {
                let c = st.color.to_rgba_array();
                mix(&mut h, u64::from(u32::from_le_bytes(c)));
            }
            let mix_paint =
                |h: &mut u64, paint: ferrum_css::style::SvgPaint, tag: u64| match paint {
                    ferrum_css::style::SvgPaint::Unspecified => mix(h, tag),
                    ferrum_css::style::SvgPaint::CurrentColor => mix(h, tag | (1 << 32)),
                    ferrum_css::style::SvgPaint::Color(c) => {
                        mix(
                            h,
                            tag | (2 << 32) | u64::from(u32::from_le_bytes(c.to_rgba_array())),
                        );
                    }
                };
            mix_paint(&mut h, st.fill, 1);
            mix_paint(&mut h, st.stroke, 2);
            if let Some(vec_st) = &st.vector {
                mix(&mut h, 1);
                mix_str(&mut h, vec_st.fill_url.as_deref());
                mix_str(&mut h, vec_st.stroke_url.as_deref());
                mix_opt_f32(&mut h, vec_st.fill_opacity);
                mix_opt_f32(&mut h, vec_st.stroke_opacity);
                if let Some(sw) = &vec_st.stroke_width {
                    mix(&mut h, 1);
                    mix_length(&mut h, sw);
                } else {
                    mix(&mut h, 0);
                }
                mix_str(&mut h, vec_st.stroke_linecap);
                if let Some(so) = &vec_st.stroke_dashoffset {
                    mix(&mut h, 1);
                    mix_length(&mut h, so);
                } else {
                    mix(&mut h, 0);
                }
                if let Some(da) = &vec_st.stroke_dasharray {
                    mix(&mut h, da.len() as u64 + 1);
                    for len in da {
                        mix_length(&mut h, len);
                    }
                } else {
                    mix(&mut h, 0);
                }
                mix_str(&mut h, vec_st.fill_rule);
                mix_str(&mut h, vec_st.text_anchor);
                mix_str(&mut h, vec_st.dominant_baseline);
            } else {
                mix(&mut h, 0);
            }
        } else {
            mix(&mut h, 0);
        }
        let mut child = node.first_child;
        while let Some(c) = child {
            if seen.insert(c) {
                stack.push(c);
            }
            child = doc.nodes.get(c.0).and_then(|n| n.next_sibling);
        }
    }
    Some(h)
}

fn record_svg_fingerprints(
    doc: &Document,
    styles: &HashMap<NodeId, ComputedStyle>,
    svg_cache: &HashMap<ferrum_layout::SvgCacheKey, RgbaImage>,
    fingerprints: &mut HashMap<NodeId, u64>,
) {
    if svg_cache.is_empty() {
        return;
    }
    for k in svg_cache.keys() {
        let svg_id = k.0;
        if !fingerprints.contains_key(&svg_id)
            && let Some(fp) = svg_subtree_fingerprint(doc, styles, svg_id)
        {
            fingerprints.insert(svg_id, fp);
        }
    }
}

/// Merges overlapping or adjacent dirty rectangles to minimize clipped paint passes
/// during retained scroll-blit, refusing to merge L-shaped pairs (such as a top
/// navbar + left sidebar) whose bounding box would inflate wasted area by more
/// than `DAMAGE_MERGE_AREA_SLACK` square pixels.
fn merge_dirty_rects(rects: Vec<Rect>) -> Vec<Rect> {
    ferrum_render::merge_damage_rects(rects.into_iter().map(damage_rect_of).collect())
        .into_iter()
        .map(rect_of_damage)
        .collect()
}



/// Requests that must not store processed results in the shared cache:
/// explicit `cache_mode: no-store` and credentials that make the response
/// request-specific.
fn request_blocks_processed_cache(req: &HttpRequest) -> bool {
    req.cache_mode == ferrum_net::CacheMode::NoStore
        || req.headers.iter().any(|(name, _)| {
            name.eq_ignore_ascii_case("authorization")
                || name.eq_ignore_ascii_case("proxy-authorization")
        })
}

/// Parses an external stylesheet or reuses a cached parsed template.
/// The returned sheet never carries document-bound `owner`/`scope`; callers
/// assign those after taking it out of the shared cache.
fn parse_stylesheet_for_response(
    resp: &HttpResponse,
    scope: u64,
    generation: u64,
    cacheable: bool,
) -> Stylesheet {
    let css_text = resp.text();
    let bytes = css_text.as_bytes();
    let digest = crate::resource_cache::content_digest(bytes);
    let variant = crate::resource_cache::variant_tag(&digest, bytes.len());
    let url = resp.final_url.to_string();
    if cacheable
        && let Some(sheet) =
            crate::resource_cache::lookup_style(scope, &url, variant, &digest, bytes.len())
    {
        return sheet;
    }
    let mut sheet = parse_stylesheet(&css_text);
    for face in &mut sheet.font_faces {
        face.sources = face
            .sources
            .iter()
            .filter_map(|src| {
                resp.final_url
                    .join(src)
                    .ok()
                    .map(|url| url.to_string())
            })
            .collect();
    }
    rewrite_stylesheet_urls(&mut sheet, &resp.final_url);
    // `@import` addresses are relative to the stylesheet URL (redirects
    // included), not to the document base. Resolving them before caching keeps
    // the template reusable when the same sheet is linked from another page.
    // If any import cannot be resolved, the relative URL stays as-is and the
    // template is not cached: reusing it from another document would resolve
    // that import against the wrong base.
    let mut imports_resolved = true;
    for import in &mut sheet.imports {
        match resp.final_url.join_subresource(import) {
            Ok(resolved) => *import = resolved.to_string(),
            Err(_) => imports_resolved = false,
        }
    }
    for rule in &mut sheet.import_rules {
        match resp.final_url.join_subresource(&rule.url) {
            Ok(resolved) => rule.url = resolved.to_string(),
            Err(_) => imports_resolved = false,
        }
    }
    if cacheable && imports_resolved {
        crate::resource_cache::store_style(
            scope,
            generation,
            &url,
            variant,
            digest,
            bytes.len(),
            &sheet,
        );
    }
    sheet
}

fn rewrite_stylesheet_urls(sheet: &mut ferrum_css::Stylesheet, base: &Url) {
    for rule in &mut sheet.rules {
        for decl in &mut rule.declarations {
            let prop = decl.property.as_str();
            let relevant = matches!(
                prop,
                "background"
                    | "background-image"
                    | "mask"
                    | "mask-image"
                    | "-webkit-mask"
                    | "-webkit-mask-image"
                    | "content"
            ) || prop.starts_with("--");
            if relevant
                && (decl
                    .value
                    .as_bytes()
                    .windows(4)
                    .any(|w| w.eq_ignore_ascii_case(b"url("))
                    || decl
                        .value
                        .as_bytes()
                        .windows(10)
                        .any(|w| w.eq_ignore_ascii_case(b"image-set(")))
            {
                decl.value = rewrite_css_urls(&decl.value, base);
            }
        }
    }
}

fn rewrite_relative_url_str(raw_u: &str, base: &Url) -> Option<String> {
    let low = raw_u.to_ascii_lowercase();
    let skip = raw_u.is_empty()
        || raw_u.starts_with('#')
        || low.starts_with("data:")
        || low.starts_with("blob:")
        || low.starts_with("http:")
        || low.starts_with("https:")
        || low.starts_with("javascript:");
    if skip {
        return None;
    }
    base.join_subresource(raw_u).ok().map(|u| u.to_string())
}

fn rewrite_image_set_inner(inner: &str, base: &Url) -> String {
    let bytes = inner.as_bytes();
    let mut out = String::with_capacity(inner.len());
    let mut i = 0usize;
    let mut after_type_fn = false;
    while i < bytes.len() {
        let b = bytes[i];
        let prev_ident = i > 0
            && (bytes[i - 1].is_ascii_alphanumeric()
                || bytes[i - 1] == b'-'
                || bytes[i - 1] == b'_');
        if !prev_ident
            && i + 5 <= bytes.len()
            && bytes[i..i + 5].eq_ignore_ascii_case(b"type(")
        {
            after_type_fn = true;
            out.push_str(&inner[i..i + 5]);
            i += 5;
            continue;
        }
        if b == b')' {
            after_type_fn = false;
            out.push(')');
            i += 1;
            continue;
        }
        if !prev_ident
            && i + 4 <= bytes.len()
            && bytes[i..i + 4].eq_ignore_ascii_case(b"url(")
        {
            let mut j = i + 4;
            let mut inner_quote: Option<u8> = None;
            let mut close: Option<usize> = None;
            while j < bytes.len() {
                let c = bytes[j];
                if let Some(q) = inner_quote {
                    if c == b'\\' && j + 1 < bytes.len() {
                        j += 2;
                        continue;
                    }
                    if c == q {
                        inner_quote = None;
                    }
                } else if c == b'"' || c == b'\'' {
                    inner_quote = Some(c);
                } else if c == b')' {
                    close = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(end) = close {
                out.push_str(&rewrite_css_urls(&inner[i..=end], base));
                i = end + 1;
                continue;
            }
        }
        if !after_type_fn && (b == b'"' || b == b'\'') {
            let q = b;
            let mut j = i + 1;
            let mut end_q = None;
            while j < bytes.len() {
                if bytes[j] == b'\\' && j + 1 < bytes.len() {
                    j += 2;
                    continue;
                }
                if bytes[j] == q {
                    end_q = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(end) = end_q {
                let raw_u = &inner[i + 1..end];
                if let Some(resolved) = rewrite_relative_url_str(raw_u, base) {
                    out.push('"');
                    for ch in resolved.chars() {
                        if ch == '"' || ch == '\\' {
                            out.push('\\');
                        }
                        out.push(ch);
                    }
                    out.push('"');
                } else {
                    out.push_str(&inner[i..=end]);
                }
                i = end + 1;
                continue;
            }
        }
        let ch = inner[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn rewrite_css_urls(val: &str, base: &Url) -> String {
    let bytes = val.as_bytes();
    let mut out = String::with_capacity(val.len());
    let mut i = 0usize;
    let mut outer_quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = outer_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                let ch = val[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                let ch2 = val[i..].chars().next().unwrap();
                out.push(ch2);
                i += ch2.len_utf8();
                continue;
            }
            if b == q {
                outer_quote = None;
            }
            let ch = val[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'"' || b == b'\'' {
            outer_quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        let prev_ident = i > 0
            && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'-' || bytes[i - 1] == b'_');
        let is_webkit_img_set = !prev_ident
            && i + 18 <= bytes.len()
            && bytes[i..i + 18].eq_ignore_ascii_case(b"-webkit-image-set(");
        let is_img_set = !prev_ident
            && i + 10 <= bytes.len()
            && bytes[i..i + 10].eq_ignore_ascii_case(b"image-set(");
        if is_webkit_img_set || is_img_set {
            let prefix_len = if is_webkit_img_set { 18 } else { 10 };
            let mut j = i + prefix_len;
            let mut depth = 1i32;
            let mut iq: Option<u8> = None;
            let mut close = None;
            while j < bytes.len() {
                let c = bytes[j];
                if let Some(q) = iq {
                    if c == b'\\' && j + 1 < bytes.len() {
                        j += 2;
                        continue;
                    }
                    if c == q {
                        iq = None;
                    }
                } else {
                    match c {
                        b'"' | b'\'' => iq = Some(c),
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                close = Some(j);
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                j += 1;
            }
            if let Some(end) = close {
                out.push_str(&val[i..i + prefix_len]);
                out.push_str(&rewrite_image_set_inner(&val[i + prefix_len..end], base));
                out.push(')');
                i = end + 1;
                continue;
            }
        }
        if !prev_ident
            && i + 4 <= bytes.len()
            && bytes[i..i + 4].eq_ignore_ascii_case(b"url(")
        {
            let mut j = i + 4;
            let mut inner_quote: Option<u8> = None;
            let mut close: Option<usize> = None;
            while j < bytes.len() {
                let c = bytes[j];
                if let Some(q) = inner_quote {
                    if c == b'\\' && j + 1 < bytes.len() {
                        j += 2;
                        continue;
                    }
                    if c == q {
                        inner_quote = None;
                    }
                } else if c == b'"' || c == b'\'' {
                    inner_quote = Some(c);
                } else if c == b')' {
                    close = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(end) = close {
                let inner = val[i + 4..end].trim();
                let raw_u = if (inner.starts_with('"') && inner.ends_with('"') && inner.len() >= 2)
                    || (inner.starts_with('\'') && inner.ends_with('\'') && inner.len() >= 2)
                {
                    &inner[1..inner.len() - 1]
                } else {
                    inner
                };
                if let Some(resolved) = rewrite_relative_url_str(raw_u, base) {
                    out.push_str("url(\"");
                    for ch in resolved.chars() {
                        if ch == '"' || ch == '\\' {
                            out.push('\\');
                        }
                        out.push(ch);
                    }
                    out.push_str("\")");
                } else {
                    out.push_str(&val[i..=end]);
                }
                i = end + 1;
                continue;
            }
        }
        let ch = val[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn get_clipboard(http:&HttpClient)->Option<String>{
    if let Some(renderer)=&http.renderer{
        return renderer.peer.request(ferrum_platform::ipc::Service::Clipboard,&(renderer.document,None::<String>)).ok().flatten();
    }
    Clipboard::get_text()
}
fn set_clipboard(http:&HttpClient,text:&str)->bool{
    if let Some(renderer)=&http.renderer{
        return text.len()<=4*1024*1024&&renderer.peer.request::<Option<String>>(
            ferrum_platform::ipc::Service::Clipboard,&(renderer.document,Some(text.to_owned()))).ok().flatten().is_some();
    }
    Clipboard::set_text(text)
}

#[cfg(test)]
mod scroll_blit_tests {
    use super::*;

    #[test]
    fn pending_background_parse_does_not_block_frames_or_reorder_scripts() {
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("about:blank").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 420., 320.);
        tab.install_html_document(
            url,
            "<!doctype html><body><script id=a></script><script id=b></script>".into(),
            None, None, &mut storage,
        );
        let js = tab.js.as_mut().unwrap();
        let a = js.doc.get_element_by_id("a").unwrap();
        let b = js.doc.get_element_by_id("b").unwrap();
        js.record_script_prepared(a);
        js.record_script_prepared(b);
        let (tx, rx) = mpsc::channel();
        let first = "document.title += '1'";
        js.eval_script("document.title = 'start'").unwrap();
        tab.ordered_scripts.push_back(PendingScript::Inline {
            nid: a, code: first.into(), pre_parsed: Some(rx),
        });
        tab.ordered_scripts.push_back(PendingScript::Inline {
            nid: b, code: "document.title += '2'".into(), pre_parsed: None,
        });
        // Keep a bounded escape even if a regression blocks in recv().
        let (resume, gate) = mpsc::channel();
        let parse = std::thread::spawn(move || {
            let _ = gate.recv_timeout(std::time::Duration::from_secs(2));
            let _ = tx.send(ferrum_js::pre_parse_script_with_url(first, None));
        });
        tab.flush_ordered_scripts_budgeted(None);
        assert_eq!(tab.ordered_scripts.len(), 2);
        tab.ensure_layout(&mut FontSystem::new());
        assert!(tab.layout.is_some());
        assert_eq!(tab.doc().unwrap().title().as_deref(), Some("start"));
        resume.send(()).unwrap();
        parse.join().unwrap();
        tab.flush_ordered_scripts_budgeted(None);
        assert!(tab.ordered_scripts.is_empty());
        assert_eq!(tab.doc().unwrap().title().as_deref(), Some("start12"));
    }

    #[test]
    fn canvas_paints_only_when_pixels_change_and_does_not_require_layout() {
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("about:blank").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 420., 320.);
        tab.install_html_document(
            url,
            "<!doctype html><body style='margin:0'><canvas id=c width=50 height=40></canvas>".into(),
            None, None, &mut storage,
        );
        let mut fonts = FontSystem::new();
        let mut painter = Painter::new(420, 320);
        let view = Rect { x: 0., y: 0., width: 420., height: 320. };
        tab.tick(&mut storage);
        tab.paint(&mut painter, &mut fonts, view, false);
        let layout = Rc::clone(tab.layout.as_ref().unwrap());
        tab.needs_repaint = false;
        tab.js.as_mut().unwrap().eval_script(
            "var counter=0;requestAnimationFrame(()=>counter++);"
        ).unwrap();
        tab.tick(&mut storage);
        assert!(!tab.needs_repaint, "an unrelated callback repainted the canvas");
        tab.js.as_mut().unwrap().eval_script(
            "var ctx=document.getElementById('c').getContext('2d'); requestAnimationFrame(()=>{ctx.fillStyle='#ff0000';ctx.fillRect(0,0,50,40)});"
        ).unwrap();
        tab.tick(&mut storage);
        assert!(tab.needs_repaint);
        assert!(!tab.needs_style_and_layout);
        tab.paint(&mut painter, &mut fonts, view, false);
        assert!(Rc::ptr_eq(&layout, tab.layout.as_ref().unwrap()));
        assert_eq!(painter.pixels[420*15 + 20] & 0xffffff, 0xff0000);
    }

    #[test]
    fn timer_forced_reflow_mutates_shared_layout_in_place() {
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("https://example.test/detach-layout").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 420., 320.);
        tab.install_html_document(
            url,
            "<!doctype html><body style='margin:0'><div id='a' style='width:10px;height:10px;background:red'></div>".into(),
            None, None, &mut storage,
        );
        let mut fonts = FontSystem::new();
        let mut painter = Painter::new(420, 320);
        let view = Rect { x: 0., y: 0., width: 420., height: 320. };
        tab.tick(&mut storage);
        tab.paint(&mut painter, &mut fonts, view, false);
        let before = Rc::as_ptr(tab.layout.as_ref().unwrap());
        let view_layout = tab.js.as_ref().unwrap().view.layout.as_ref().unwrap();
        assert!(
            Rc::ptr_eq(tab.layout.as_ref().unwrap(), view_layout),
            "tab and script view share the retained layout between frames"
        );
        tab.js.as_mut().unwrap().eval_script(
            "setTimeout(function(){var a=document.getElementById('a'); a.style.width='20px'; a.getBoundingClientRect();}, 0);"
        ).unwrap();
        tab.tick(&mut storage);
        let a = tab.doc().unwrap().get_element_by_id("a").unwrap();
        assert_eq!(tab.js.as_ref().unwrap().node_bounds[&a].2, 20.0);
        assert_eq!(
            Rc::as_ptr(tab.layout.as_ref().unwrap()),
            before,
            "a timer forced reflow must update the shared layout tree in place instead of deep-cloning it"
        );
        tab.paint(&mut painter, &mut fonts, view, false);
        assert_eq!(tab.layout.as_ref().unwrap().node_bounds[&a].width, 20.0);
    }

    #[test]
    fn scroll_blit_with_fixed_and_sticky_overlays_matches_full_paint_exactly() {
        let mut html = String::from(
            "<!doctype html><html><head><style>\
            html,body{margin:0;padding:0;background:#f4f6fa;}\
            .hdr{position:fixed;top:0;left:0;right:0;height:44px;background:#1e3a8a;color:#fff;z-index:10;box-shadow:0 2px 6px rgba(0,0,0,0.25);}\
            .sec{padding:60px 16px 16px 16px;}\
            .stick{position:sticky;top:44px;height:32px;background:#0f766e;color:#fff;z-index:5;}\
            .card{height:56px;margin:10px 0;background:#ffffff;border:1px solid #cbd5e1;border-radius:8px;}\
            </style></head><body>\
            <div class='hdr'>Fixed Header</div>\
            <div class='sec'><div class='stick'>Sticky Banner</div>",
        );
        for i in 0..30 {
            html.push_str(&format!("<div class='card'>Row {i} content</div>"));
        }
        html.push_str("</div></body></html>");

        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/scroll").unwrap();
        let mut blitted_tab = Tab::empty(1, url.clone(), http.clone(), &storage, 420.0, 320.0);
        blitted_tab.install_html_document(url.clone(), html.clone(), None, None, &mut storage);

        let mut reference_tab = Tab::empty(2, url.clone(), http, &storage, 420.0, 320.0);
        reference_tab.install_html_document(url, html, None, None, &mut storage);

        let vp = Rect {
            x: 0.0,
            y: 0.0,
            width: 420.0,
            height: 320.0,
        };
        let mut fonts = FontSystem::new();
        let mut blitted = Painter::new(420, 320);
        let mut reference = Painter::new(420, 320);

        // Initial full paint populates retained scroll buffer state and builds layout for both tabs.
        blitted_tab.paint(&mut blitted, &mut fonts, vp, false);
        reference_tab.paint(&mut reference, &mut fonts, vp, false);
        assert_eq!(blitted_tab.retained_scroll_bufs.len(), 1);
        assert_eq!(blitted.pixels, reference.pixels);
        let initial_epoch = blitted_tab.paint_epoch;

        // Consecutive multi-step scroll-blit (down across sticky activation, further down, then up)
        // WITHOUT clearing `retained_scroll_bufs` between steps.
        for dy in [80.0f32, 110.0, 95.0, -70.0, -120.0] {
            blitted_tab.scroll_by(0.0, dy);
            blitted_tab.paint(&mut blitted, &mut fonts, vp, false);

            reference_tab.scroll_by(0.0, dy);
            reference_tab.bump_paint_epoch();
            reference_tab.paint(&mut reference, &mut fonts, vp, false);
            assert_eq!(blitted_tab.scroll_y, reference_tab.scroll_y);
            assert_eq!(blitted_tab.paint_epoch, initial_epoch);
            assert_eq!(blitted_tab.retained_scroll_bufs.len(), 1);
            assert_eq!(
                blitted_tab.retained_scroll_bufs[0].scroll_y,
                blitted_tab.scroll_y
            );
            assert_eq!(
                blitted.pixels, reference.pixels,
                "consecutive scroll-blit pixel mismatch after dy={dy} at scroll_y={}",
                blitted_tab.scroll_y
            );
        }
    }

    #[test]
    fn indeterminate_progress_repaints_during_retained_scroll_blit() {
        // Chrome 159 (probe_codex7.py): the indeterminate sweep keeps moving
        // while the page scrolls; the retained scroll blit must repaint the
        // control at the new animation time instead of shifting a frozen frame.
        let html = String::from(
            "<!doctype html><html><head><style>html,body{margin:0;padding:0;background:#fff;}</style></head><body>\
            <progress id='p' style='position:absolute;left:20px;top:200px;width:200px;height:20px'></progress>\
            <div style='height:1200px;width:1px'></div></body></html>",
        );
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/progress-scroll").unwrap();
        let mut tab = Tab::empty(30, url.clone(), http, &storage, 360.0, 240.0);
        tab.install_html_document(url, html, None, None, &mut storage);
        let vp = Rect { x: 0.0, y: 0.0, width: 360.0, height: 240.0 };
        let mut fonts = FontSystem::new();
        let mut painter = Painter::new(360, 240);
        let pixel = |painter: &Painter, x: usize, y: usize| -> (u8, u8, u8) {
            let v = painter.pixels[y * painter.width as usize + x] & 0xffffff;
            (((v >> 16) & 0xff) as u8, ((v >> 8) & 0xff) as u8, (v & 0xff) as u8)
        };

        // Initial paint near animation time 0: the capsule sits at the left edge.
        tab.js.as_mut().unwrap().start_instant = std::time::Instant::now();
        tab.paint(&mut painter, &mut fonts, vp, false);
        assert_eq!(tab.retained_scroll_bufs.len(), 1);
        assert_eq!(pixel(&painter, 45, 210), (0, 117, 255));
        assert_eq!(pixel(&painter, 120, 210), (239, 239, 239));

        tab.tick(&mut storage);
        assert!(tab.has_progress_animation());
        tab.scroll_by(0.0, 100.0);
        tab.js.as_mut().unwrap().start_instant =
            std::time::Instant::now() - std::time::Duration::from_millis(500);
        tab.paint(&mut painter, &mut fonts, vp, false);
        assert!(
            tab.last_paint_damage.scroll_shift.is_some(),
            "scroll blit stays active while progress animates"
        );
        assert_eq!(
            pixel(&painter, 45, 110),
            (239, 239, 239),
            "left of the new capsule must be track, not the shifted old frame"
        );
        assert_eq!(
            pixel(&painter, 120, 110),
            (0, 117, 255),
            "sweep must be repainted at the new animation time after scrolling"
        );
    }

    #[test]
    fn indeterminate_progress_scheduler_stops_when_offscreen_or_hidden_and_fixed_pseudo_disables_blit() {
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let vp = Rect { x: 0.0, y: 0.0, width: 360.0, height: 240.0 };
        let mut fonts = FontSystem::new();
        let mut painter = Painter::new(360, 240);

        // Offscreen indeterminate progress must not keep the animation scheduler running.
        let url = Url::parse("https://example.test/progress-offscreen").unwrap();
        let mut tab = Tab::empty(31, url.clone(), http.clone(), &storage, 360.0, 240.0);
        tab.install_html_document(
            url,
            "<!doctype html><html><body style='margin:0'>\
            <progress style='position:absolute;left:20px;top:800px;width:200px;height:20px'></progress>\
            <div style='height:1400px;width:1px'></div></body></html>".into(),
            None,
            None,
            &mut storage,
        );
        tab.stop_loading();
        tab.paint(&mut painter, &mut fonts, vp, false);
        tab.needs_repaint = false;
        tab.tick(&mut storage);
        assert!(!tab.has_progress_animation());
        assert!(!tab.needs_repaint);
        assert!(!tab.has_fast_active_work());
        tab.scroll_by(0.0, 700.0);
        tab.needs_repaint = false;
        tab.tick(&mut storage);
        assert!(tab.has_progress_animation());
        assert!(tab.needs_repaint);
        assert!(tab.has_fast_active_work());

        // Hidden fallback bar disables animation even inside the viewport.
        let url2 = Url::parse("https://example.test/progress-hidden-bar").unwrap();
        let mut tab2 = Tab::empty(32, url2.clone(), http.clone(), &storage, 360.0, 240.0);
        tab2.install_html_document(
            url2,
            "<!doctype html><html><head><style>\
            #h { appearance:none; position:absolute; left:20px; top:20px; width:200px; height:20px; }\
            #h::-webkit-progress-bar { display:none; }\
            #v { appearance:none; position:absolute; left:20px; top:60px; width:200px; height:20px; }\
            #v::-webkit-progress-value { opacity:0; }\
            </style></head><body style='margin:0'>\
            <progress id='h'></progress><progress id='v'></progress></body></html>".into(),
            None,
            None,
            &mut storage,
        );
        tab2.stop_loading();
        tab2.paint(&mut painter, &mut fonts, vp, false);
        tab2.needs_repaint = false;
        tab2.tick(&mut storage);
        assert!(!tab2.has_progress_animation());
        assert!(!tab2.needs_repaint);
        assert!(!tab2.has_fast_active_work());

        // Fixed background on a control pseudo-element must disable retained scroll-blit.
        let url3 = Url::parse("https://example.test/progress-fixed-pseudo").unwrap();
        let mut tab3 = Tab::empty(33, url3.clone(), http, &storage, 360.0, 240.0);
        tab3.install_html_document(
            url3,
            "<!doctype html><html><head><style>\
            #p { appearance:none; position:absolute; left:20px; top:20px; width:200px; height:20px; }\
            #p::-webkit-progress-value { background:linear-gradient(red, blue) fixed; }\
            </style></head><body style='margin:0'>\
            <progress id='p' value='0.5'></progress>\
            <div style='height:1200px;width:1px'></div></body></html>".into(),
            None,
            None,
            &mut storage,
        );
        tab3.paint(&mut painter, &mut fonts, vp, false);
        assert!(tab3.has_fixed_bg);
        assert!(tab3.retained_scroll_bufs.is_empty());
        tab3.scroll_by(0.0, 100.0);
        tab3.paint(&mut painter, &mut fonts, vp, false);
        assert!(tab3.last_paint_damage.scroll_shift.is_none());
    }

    #[test]
    fn caret_blink_without_focused_control_and_localized_hover_preserve_scroll_blit() {
        let html = String::from(
            "<!doctype html><html><head><style>\
            html,body{margin:0;padding:0;background:#fff;}\
            a{display:block;height:40px;color:#1d4ed8;text-decoration:none;}\
            a:hover{color:#dc2626;text-decoration:underline;background:#fef2f2;}\
            </style></head><body>\
            <a id='l1' href='#1'>First Link</a>\
            <a id='l2' href='#2'>Second Link</a>\
            <div style='height:1200px'>Spacer</div></body></html>",
        );
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/hover-scroll").unwrap();
        let mut fast = Tab::empty(10, url.clone(), http.clone(), &storage, 360.0, 240.0);
        fast.install_html_document(url.clone(), html.clone(), None, None, &mut storage);
        let mut ref_tab = Tab::empty(11, url.clone(), http, &storage, 360.0, 240.0);
        ref_tab.install_html_document(url, html, None, None, &mut storage);

        let vp = Rect { x: 0.0, y: 0.0, width: 360.0, height: 240.0 };
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(360, 240);
        let mut ref_p = Painter::new(360, 240);

        // 1. Initial paint with caret_visible = false.
        fast.paint(&mut fast_p, &mut fonts, vp, false);
        ref_tab.paint(&mut ref_p, &mut fonts, vp, false);
        let epoch0 = fast.paint_epoch;
        assert_eq!(fast.retained_scroll_bufs.len(), 1);
        assert_eq!(fast_p.pixels, ref_p.pixels);

        // 2. Scroll with caret_visible flipped to true while no control is focused:
        //    must STILL hit retained scroll-blit without invalidating `paint_epoch`!
        fast.scroll_by(0.0, 60.0);
        fast.paint(&mut fast_p, &mut fonts, vp, true);
        ref_tab.scroll_by(0.0, 60.0);
        ref_tab.bump_paint_epoch();
        ref_tab.paint(&mut ref_p, &mut fonts, vp, true);
        assert_eq!(fast.paint_epoch, epoch0);
        assert_eq!(fast.retained_scroll_bufs.len(), 1);
        assert_eq!(fast_p.pixels, ref_p.pixels);

        // 3. Apply a paint-only :hover change on #l2: must preserve `retained_scroll_bufs`
        //    and pixel-match a full repaint!
        let l2 = fast.doc().unwrap().get_element_by_id("l2").unwrap();
        let ref_l2 = ref_tab.doc().unwrap().get_element_by_id("l2").unwrap();
        fast.interaction.hovered.insert(l2);
        fast.hover_changed_nodes.push(l2);
        fast.hover_style_dirty = true;
        fast.apply_hover_styles();
        assert_eq!(fast.paint_epoch, epoch0, "localized hover must not nuke retained_scroll_bufs");
        assert!(fast.retained_scroll_bufs.iter().all(|e| !e.pending_damage_nodes.is_empty()));
        fast.paint(&mut fast_p, &mut fonts, vp, false);

        ref_tab.interaction.hovered.insert(ref_l2);
        ref_tab.hover_changed_nodes.push(ref_l2);
        ref_tab.hover_style_dirty = true;
        ref_tab.apply_hover_styles();
        ref_tab.bump_paint_epoch();
        ref_tab.paint(&mut ref_p, &mut fonts, vp, false);
        assert_eq!(fast_p.pixels, ref_p.pixels, "localized hover repaint must pixel-match full paint");
    }

    #[test]
    fn limited_scope_root_hover_updates_layout_on_pointer_entry_and_exit() {
        let html = r#"<!doctype html><style>
            body { margin:0 }
            .area { width:160px; height:80px }
            #item, #excluded { width:11px; height:10px }
            @scope (.area:hover) to (.limit) { #item, #excluded { width:51px } }
        </style><section class=area><div id=item></div>
            <div class=limit><div id=excluded></div></div>
        </section>"#;
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("https://example.test/scope-hover").unwrap();
        let mut fonts = FontSystem::new();
        let mut tab = Tab::empty(12, url.clone(), HttpClient::new(), &storage, 320., 160.);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        tab.ensure_layout(&mut fonts);
        let item = tab.doc().unwrap().get_element_by_id("item").unwrap();
        let excluded = tab.doc().unwrap().get_element_by_id("excluded").unwrap();
        let vp = Rect { x: 0., y: 0., width: 320., height: 160. };
        assert!(tab.stylesheets_use_hover());
        assert_eq!(tab.layout.as_ref().unwrap().node_bounds[&item].width, 11.);
        // Point at the section itself, so neither tested descendant is hovered.
        for (x, width) in [(100., 51.), (250., 11.)] {
            tab.handle_mouse_move(vp, x, 50., Modifiers::default(), &mut fonts);
            tab.ensure_layout(&mut fonts);
            let boxes = &tab.layout.as_ref().unwrap().node_bounds;
            assert_eq!(boxes[&item].width, width);
            assert_eq!(boxes[&excluded].width, 11.);
        }
    }

    #[test]
    fn hover_on_transition_link_synchronizes_css_transition_while_unrelated_hover_stays_fast() {
        let html = r#"<!doctype html><html><head><style>
            a { display: inline-block; color: rgb(0, 0, 255); width: 40px; }
            #t { transition: color 1s linear; }
            #t:hover { color: rgb(255, 0, 0); }
            #w { transition: width 1s linear; }
            #w:hover { width: 80px; }
            #plain:hover { color: rgb(0, 128, 0); }
        </style></head><body><a id="t">T</a><a id="w">W</a><a id="plain">P</a></body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/transition-hover").unwrap();
        let mut fonts = FontSystem::new();
        let mut tab = Tab::empty(12, url.clone(), http, &storage, 320.0, 120.0);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        tab.ensure_layout(&mut fonts);
        let t = tab.doc().unwrap().get_element_by_id("t").unwrap();
        let w = tab.doc().unwrap().get_element_by_id("w").unwrap();
        let plain = tab.doc().unwrap().get_element_by_id("plain").unwrap();

        // 1. Hovering `#plain` does NOT touch `#t` -> stays on localized fast path (`needs_style_and_layout == false`).
        tab.interaction.hovered.insert(plain);
        tab.hover_changed_nodes.push(plain);
        tab.hover_style_dirty = true;
        tab.apply_hover_styles();
        assert!(!tab.needs_style_and_layout, "unrelated hover must not trigger full layout");

        // 2. Hovering `#t` (`transition: color 1s linear`, paint-only) registers the CSS
        //    transition in-place via `sample_animations_for_nodes` WITHOUT full relayout!
        tab.interaction.hovered.clear();
        tab.interaction.hovered.insert(t);
        tab.hover_changed_nodes.extend([plain, t]);
        tab.hover_style_dirty = true;
        tab.apply_hover_styles();
        assert!(
            !tab.needs_style_and_layout,
            "paint-only transition hover must stay on localized fast path without full layout"
        );
        {
            let js = tab.js.as_mut().unwrap();
            let count = js.eval_script("document.getAnimations().length").unwrap();
            assert_eq!(js.val_to_string(&count), "1", "paint-only CSS transition must be registered immediately on hover");
        }

        // 3. Hovering `#w` (`transition: width 1s linear`, layout-affecting) falls back to full sync.
        tab.interaction.hovered.insert(w);
        tab.hover_changed_nodes.push(w);
        tab.hover_style_dirty = true;
        tab.apply_hover_styles();
        assert!(tab.needs_style_and_layout, "layout-affecting transition hover must request full layout");
        tab.ensure_layout(&mut fonts);
        let js = tab.js.as_mut().unwrap();
        let count = js.eval_script("document.getAnimations().length").unwrap();
        assert_eq!(js.val_to_string(&count), "2", "layout CSS transition must be registered on hover");
    }
    #[test]
    fn scroll_blit_with_filtered_fixed_header_matches_full_paint() {
        let mut html = String::from(
            "<!doctype html><html><head><style>            html,body{margin:0;padding:0;background:#eef2f7;}            .hdr{position:fixed;top:0;left:0;right:0;height:42px;background:#1e3a8a;color:#fff;z-index:10;                 filter:blur(1.5px) drop-shadow(0 3px 4px rgba(0,0,0,0.5));}            .sec{padding:70px 14px 14px 14px;}            .card{height:52px;margin:9px 0;background:#fff;border:1px solid #cbd5e1;border-radius:7px;}            </style></head><body>            <div class='hdr'>Filtered Header</div>
<div class='sec'>",
        );
        for i in 0..28 {
            html.push_str(&format!("<div class='card'>Filtered row {i}</div>"));
        }
        html.push_str("</div></body></html>");
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/filter-scroll").unwrap();
        let mut fast = Tab::empty(20, url.clone(), http.clone(), &storage, 420.0, 320.0);
        fast.install_html_document(url.clone(), html.clone(), None, None, &mut storage);
        let mut reference = Tab::empty(21, url.clone(), http, &storage, 420.0, 320.0);
        reference.install_html_document(url, html, None, None, &mut storage);
        let vp = Rect { x: 0.0, y: 0.0, width: 420.0, height: 320.0 };
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(420, 320);
        let mut ref_p = Painter::new(420, 320);
        fast.paint(&mut fast_p, &mut fonts, vp, false);
        reference.paint(&mut ref_p, &mut fonts, vp, false);
        assert_eq!(fast_p.pixels, ref_p.pixels);
        let epoch0 = fast.paint_epoch;
        let hits0 = fast.scroll_blit_hits;
        for (step, dy) in [64.0f32, 96.0, 80.0, -72.0, -110.0].into_iter().enumerate() {
            fast.scroll_by(0.0, dy);
            fast.paint(&mut fast_p, &mut fonts, vp, false);
            reference.scroll_by(0.0, dy);
            reference.bump_paint_epoch();
            reference.paint(&mut ref_p, &mut fonts, vp, false);
            assert_eq!(fast.paint_epoch, epoch0, "filter bailout must not force full repaint at step {step}");
            assert_eq!(
                fast.scroll_blit_hits,
                hits0 + step as u64 + 1,
                "expected retained scroll-blit hit at step {step}"
            );
            assert_eq!(fast_p.pixels, ref_p.pixels, "filtered fixed header scroll-blit mismatch at step {step}");
        }
    }

    #[test]
    fn horizontal_and_diagonal_inner_scroll_match_full_paint_at_zoom() {
        let html = r#"<!doctype html><style>
            html,body{margin:0;background:#ffeedd}
            #sc{width:180px;height:120px;margin:20px;border:3px solid #071223;
                border-radius:13px;overflow:auto;position:relative}
            #lane{width:520px;height:260px;background:linear-gradient(70deg,#203344,#cb4040)}
            #sticky{position:sticky;left:0;top:0;width:36px;height:28px;background:#00dd44}
            #tile{position:absolute;left:230px;top:35px;width:70px;height:48px;background:#0044ff}
            </style><div id=sc><div id=lane><div id=sticky></div><div id=tile></div></div></div>
            <div style="height:1200px"></div>"#;
        for zoom in [1., 1.5, 2.] {
            let mut storage = BrowserStorage::in_memory();
            let url = Url::parse("https://example.test/horizontal-scroll").unwrap();
            let vp = Rect { x: 0., y: 0., width: 520., height: 400. };
            let mut create = |id| {
                let mut tab = Tab::empty(id, url.clone(), HttpClient::new(), &storage, vp.width, vp.height);
                tab.install_html_document(url.clone(), html.into(), None, None, &mut storage);
                tab.set_zoom(zoom);
                tab
            };
            let mut fast = create(52);
            let mut full = create(53);
            let mut retained = Painter::new(520, 400);
            let mut reference = Painter::new(520, 400);
            let mut fonts = FontSystem::new();
            fast.paint(&mut retained, &mut fonts, vp, false);
            full.paint(&mut reference, &mut fonts, vp, false);
            let sc = fast.doc().unwrap().get_element_by_id("sc").unwrap();
            let hits = fast.scroll_blit_hits;
            for (i, (dx, dy, left)) in [(84., 0., 84.), (36., 20., 120.), (-120., -20., 0.)]
                .into_iter().enumerate()
            {
                for tab in [&mut fast, &mut full] {
                    tab.scroll_at(vp, 90. * zoom, 60. * zoom, dx * zoom, dy * zoom);
                }
                assert_eq!(fast.elem_scroll_x.get(&sc).copied().unwrap_or(0.), left);
                fast.paint(&mut retained, &mut fonts, vp, false);
                full.bump_paint_epoch();
                full.paint(&mut reference, &mut fonts, vp, false);
                assert!(retained.pixels == reference.pixels, "clipped paint diverged at zoom {zoom}, step {i}");
                assert_eq!(fast.scroll_blit_hits, hits + i as u64 + 1, "zoom {zoom}, step {i}");
            }
        }
    }

    #[test]
    fn inner_scroll_fast_path_matches_full_paint_and_preserves_doc_blit() {
        let mut html = String::from(
            "<!doctype html><html><head><style>            html,body{margin:0;padding:0;background:#f8fafc;}            .hdr{position:fixed;top:0;left:0;right:0;height:38px;background:#0f766e;color:#fff;z-index:20;}            #sc{position:relative;margin:56px 0 0 30px;width:250px;height:170px;overflow-y:auto;                padding:8px;border:2px solid #334155;border-radius:12px;background:linear-gradient(180deg,#f1f5f9,#e2e8f0);}            .row{height:34px;margin:4px 0;background:#fff;border:1px solid #94a3b8;}            .tall{height:1200px;}            .overlay{position:fixed;right:8px;top:70px;width:90px;height:60px;background:#f59e0b;z-index:30;}            </style></head><body>            <div class='hdr'>Header</div><div class='overlay'>Overlay</div>            <div id='sc'>",
        );
        for i in 0..30 {
            html.push_str(&format!("<div class='row'>Inner <b>row {i}</b></div>"));
        }
        html.push_str("</div><div class='tall'>Page tail</div></body></html>");
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/inner-scroll").unwrap();
        let mut fast = Tab::empty(30, url.clone(), http.clone(), &storage, 420.0, 320.0);
        fast.install_html_document(url.clone(), html.clone(), None, None, &mut storage);
        let mut reference = Tab::empty(31, url.clone(), http, &storage, 420.0, 320.0);
        reference.install_html_document(url, html, None, None, &mut storage);
        let vp = Rect { x: 0.0, y: 0.0, width: 420.0, height: 320.0 };
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(420, 320);
        let mut ref_p = Painter::new(420, 320);
        fast.paint(&mut fast_p, &mut fonts, vp, false);
        reference.paint(&mut ref_p, &mut fonts, vp, false);
        assert_eq!(fast_p.pixels, ref_p.pixels);
        let epoch0 = fast.paint_epoch;
        let hits = fast.scroll_blit_hits;
        let sc_id = fast.doc().unwrap().get_element_by_id("sc").unwrap();
        assert_eq!(
            fast.layout.as_ref().unwrap().node_bounds.get(&sc_id).map(|r| (r.x, r.y, r.width, r.height)),
            Some((30.0, 56.0, 270.0, 190.0)),
            "test fixture scroller geometry changed"
        );
        // Scroll the inner container with the wheel at a point inside its scrollport.
        for (step, dy) in [70.0f32, 95.0, -60.0].into_iter().enumerate() {
            fast.scroll_at(vp, 120.0, 140.0, 0.0, dy);
            assert!(fast.elem_scroll_y.contains_key(&sc_id), "wheel must target the inner scroller at step {step}");
            fast.paint(&mut fast_p, &mut fonts, vp, false);
            reference.scroll_at(vp, 120.0, 140.0, 0.0, dy);
            reference.bump_paint_epoch();
            reference.paint(&mut ref_p, &mut fonts, vp, false);
            assert_eq!(fast.elem_scroll_y, reference.elem_scroll_y);
            assert_eq!(fast.paint_epoch, epoch0, "inner scroll must not invalidate retained buffer at step {step}");
            assert_eq!(
                fast.scroll_blit_hits,
                hits + step as u64 + 1,
                "inner scroll should use clipped retained repaint at step {step}"
            );
            assert_eq!(fast_p.pixels, ref_p.pixels, "inner scroll clipped repaint mismatch at step {step}");
        }
        // Document scroll while an inner scroll offset is active must still use the
        // retained viewport blit with the correct fixed/sticky rects.
        for (step, dy) in [110.0f32, 90.0, -80.0].into_iter().enumerate() {
            fast.scroll_by(0.0, dy);
            fast.paint(&mut fast_p, &mut fonts, vp, false);
            reference.scroll_by(0.0, dy);
            reference.bump_paint_epoch();
            reference.paint(&mut ref_p, &mut fonts, vp, false);
            assert_eq!(fast.scroll_y, reference.scroll_y);
            assert_eq!(fast.paint_epoch, epoch0, "doc scroll with inner offset must stay on retained buffer at step {step}");
            assert_eq!(
                fast.scroll_blit_hits,
                hits + 3 + step as u64 + 1,
                "doc scroll should use retained blit with active inner offset at step {step}"
            );
            assert_eq!(fast_p.pixels, ref_p.pixels, "doc scroll with inner offset mismatch at step {step}");
        }
    }

    #[test]
    fn scroll_blit_l_shaped_app_shell_excludes_fixed_bars_and_matches_full_paint() {
        // VK-Video-like L-shaped app shell: full-width opaque fixed top navbar
        // with box-shadow overhang + opaque fixed left sidebar + sticky feed header
        // + rounded cards + paint-only shimmer animation.
        let mut html = String::from(
            r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#0f172a;color:#e2e8f0;}
            .nav{position:fixed;top:0;left:0;right:0;height:48px;background:#1e293b;z-index:100;
                 box-shadow:0 4px 6px rgba(0,0,0,0.45);}
            .side{position:fixed;top:48px;left:0;width:220px;bottom:0;background:#172033;z-index:90;}
            .feed{margin-left:220px;padding:60px 16px 24px 16px;}
            .sticky-bar{position:sticky;top:48px;height:28px;background:#334155;z-index:20;margin-bottom:8px;}
            .card{height:68px;margin:10px 0;background:#1e293b;border-radius:10px;border:1px solid #334155;padding:8px;}
            </style></head><body>
            <div class="nav">Top Navbar</div>
            <div class="side">Sidebar Menu</div>
            <div class="feed"><div class="sticky-bar">Category Chips</div>"#,
        );
        for i in 0..32 {
            html.push_str(&format!("<div class='card'>Video card #{i}</div>"));
        }
        html.push_str("</div></body></html>");

        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/l-shell").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 960.0, height: 600.0 };
        let mut fast = Tab::empty(60, url.clone(), http.clone(), &storage, vp.width, vp.height);
        fast.install_html_document(url.clone(), html.clone(), None, None, &mut storage);
        let mut reference = Tab::empty(61, url.clone(), http, &storage, vp.width, vp.height);
        reference.install_html_document(url, html, None, None, &mut storage);

        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(960, 600);
        let mut ref_p = Painter::new(960, 600);
        fast.paint(&mut fast_p, &mut fonts, vp, false);
        reference.paint(&mut ref_p, &mut fonts, vp, false);
        assert_eq!(fast_p.pixels, ref_p.pixels);

        // Verify `scroll_blit_fixed_plan` trimmed BOTH the 48px top navbar and 220px left sidebar!
        let plan = fast
            .layout
            .as_ref()
            .unwrap()
            .scroll_blit_fixed_plan(0.0, 0.0, None)
            .expect("fixed plan");
        assert!(
            (plan.scroll_subrect.x - 220.0).abs() < 1.0
                && (plan.scroll_subrect.y - 48.0).abs() < 1.0
                && (plan.scroll_subrect.width - 740.0).abs() < 1.0
                && (plan.scroll_subrect.height - 552.0).abs() < 1.0,
            "expected trimmed feed subrect (220,48,740,552), got {:?}",
            plan.scroll_subrect
        );

        let hits0 = fast.scroll_blit_hits;
        let steps = [100.0f32, 100.0, 64.0, 128.0, -96.0, -100.0, 80.0];
        for (idx, dy) in steps.into_iter().enumerate() {
            fast.scroll_by(0.0, dy);
            fast.paint(&mut fast_p, &mut fonts, vp, false);
            reference.scroll_by(0.0, dy);
            reference.bump_paint_epoch();
            reference.paint(&mut ref_p, &mut fonts, vp, false);
            assert_eq!(
                fast.scroll_blit_hits,
                hits0 + idx as u64 + 1,
                "L-shaped app shell must hit scroll_blit at step {idx}"
            );
            assert_eq!(
                fast_p.pixels, ref_p.pixels,
                "L-shaped app shell scroll_blit pixel mismatch at step {idx}"
            );
        }
    }

    #[test]
    fn scroll_blit_does_not_trim_fixed_bar_under_higher_z_scrolling_layer() {
        let mut html = String::from(
            r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#f8fafc;}
            .nav{position:fixed;top:0;left:0;right:0;height:48px;background:#1e3a8a;z-index:10;}
            .above{position:relative;z-index:50;margin:60px 20px;height:80px;background:#dc2626;}
            .spacer{height:1600px;}
            </style></head><body>
            <div class="nav">Low-Z Navbar</div>
            <div class="above">Higher-Z Scrolling Card</div>
            <div class="spacer"></div></body></html>"#,
        );
        html.push_str("");
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/z-above-fixed").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 400.0, height: 320.0 };
        let mut fast = Tab::empty(62, url.clone(), http.clone(), &storage, vp.width, vp.height);
        fast.install_html_document(url.clone(), html.clone(), None, None, &mut storage);
        let mut reference = Tab::empty(63, url.clone(), http, &storage, vp.width, vp.height);
        reference.install_html_document(url, html, None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(400, 320);
        let mut ref_p = Painter::new(400, 320);
        fast.paint(&mut fast_p, &mut fonts, vp, false);
        reference.paint(&mut ref_p, &mut fonts, vp, false);

        // Must NOT trim the fixed navbar because `.above` has z-index 50 > 10!
        let plan = fast.layout.as_ref().unwrap().scroll_blit_fixed_plan(0.0, 0.0, None).unwrap();
        assert_eq!(plan.scroll_subrect.y, 0.0, "higher-z scrolling card must prevent trimming low-z navbar");

        for dy in [40.0f32, 35.0, -50.0] {
            fast.scroll_by(0.0, dy);
            fast.paint(&mut fast_p, &mut fonts, vp, false);
            reference.scroll_by(0.0, dy);
            reference.bump_paint_epoch();
            reference.paint(&mut ref_p, &mut fonts, vp, false);
            assert_eq!(fast_p.pixels, ref_p.pixels, "z-index overlap scroll mismatch at dy={dy}");
        }
    }

    #[test]
    fn inner_solid_scrollport_uses_scroll_rect_y_and_matches_full_paint() {
        let mut html = String::from(
            r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#e2e8f0;}
            #sc{position:relative;margin:24px;width:280px;height:200px;overflow-y:auto;
                background:#ffffff;border:2px solid #0f172a;border-radius:10px;padding:6px;}
            .item{height:32px;margin:4px 0;background:#38bdf8;border-radius:4px;}
            .badge{position:fixed;left:220px;top:90px;width:70px;height:40px;background:#f97316;z-index:20;}
            </style></head><body><div class="badge">Fix</div><div id="sc">"#,
        );
        for i in 0..30 {
            html.push_str(&format!("<div class='item'>Item {i}</div>"));
        }
        html.push_str("</div></body></html>");
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/inner-solid-blit").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 420.0, height: 300.0 };
        let mut fast = Tab::empty(64, url.clone(), http.clone(), &storage, vp.width, vp.height);
        fast.install_html_document(url.clone(), html.clone(), None, None, &mut storage);
        let mut reference = Tab::empty(65, url.clone(), http, &storage, vp.width, vp.height);
        reference.install_html_document(url, html, None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(420, 300);
        let mut ref_p = Painter::new(420, 300);
        fast.paint(&mut fast_p, &mut fonts, vp, false);
        reference.paint(&mut ref_p, &mut fonts, vp, false);
        assert_eq!(fast_p.pixels, ref_p.pixels);

        let sc_id = fast.doc().unwrap().get_element_by_id("sc").unwrap();
        assert!(
            fast.layout.as_ref().unwrap().inner_scroll_blit_spec(sc_id, 0.0, 0.0, None).is_some(),
            "solid-background rounded inner scroller must be eligible for scroll_rect_y"
        );
        let hits0 = fast.scroll_blit_hits;
        for (step, dy) in [48.0f32, 64.0, 52.0, -40.0, -60.0].into_iter().enumerate() {
            fast.scroll_at(vp, 120.0, 120.0, 0.0, dy);
            fast.paint(&mut fast_p, &mut fonts, vp, false);
            reference.scroll_at(vp, 120.0, 120.0, 0.0, dy);
            reference.bump_paint_epoch();
            reference.paint(&mut ref_p, &mut fonts, vp, false);
            assert_eq!(fast.scroll_blit_hits, hits0 + step as u64 + 1);
            assert_eq!(
                fast_p.pixels, ref_p.pixels,
                "inner scroll_rect_y pixel mismatch at step {step}"
            );
        }
    }

    #[test]
    fn scroll_blit_with_transform_shimmer_animation_matches_full_paint() {
        // VK-Video-like L-shaped app shell with active `transform: translateX(...)`
        // leaf shimmer animations inside `overflow: hidden` cards. Localized
        // transform updates must preserve `scroll_blit` and match full paint bit-for-bit!
        let mut html = String::from(
            r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#0f172a;}
            @keyframes shim { from { transform: translateX(0px); } to { transform: translateX(80px); } }
            .nav{position:fixed;top:0;left:0;right:0;height:44px;background:#1e293b;z-index:50;}
            .side{position:fixed;top:44px;left:0;width:160px;bottom:0;background:#172033;z-index:40;}
            .feed{margin-left:160px;padding:56px 16px 24px 16px;}
            .card{position:relative;height:64px;margin:10px 0;background:#1e293b;overflow:hidden;border-radius:8px;}
            .shimmer{display:block;width:48px;height:64px;background:#38bdf8;animation:shim 400ms linear infinite;}
            </style></head><body>
            <div class="nav">Nav</div><div class="side">Side</div><div class="feed">"#,
        );
        for _ in 0..24 {
            html.push_str("<div class='card'><span class='shimmer'></span></div>");
        }
        html.push_str("</div></body></html>");
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/shimmer-blit").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 640.0, height: 420.0 };
        let mut fast = Tab::empty(66, url.clone(), http, &storage, vp.width, vp.height);
        fast.reduced_motion = false;
        fast.install_html_document(url, html, None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(640, 420);
        let mut ref_p = Painter::new(640, 420);
        fast.paint(&mut fast_p, &mut fonts, vp, false);
        // Settle initial `dom_mutated` from `install_html_document` so the scroll loop
        // exercises steady-state animated scroll-blit.
        let _ = fast.tick_input(&mut storage);
        fast.ensure_layout(&mut fonts);
        fast.paint(&mut fast_p, &mut fonts, vp, false);

        let epoch0 = fast.paint_epoch;
        let hits0 = fast.scroll_blit_hits;
        for (step, dy) in [80.0f32, 80.0, 64.0, -64.0].into_iter().enumerate() {
            std::thread::sleep(std::time::Duration::from_millis(25));
            fast.scroll_by(0.0, dy);
            let _ = fast.tick_input(&mut storage);
            fast.ensure_layout(&mut fonts);
            fast.paint(&mut fast_p, &mut fonts, vp, false);
            assert_eq!(
                fast.paint_epoch, epoch0,
                "leaf transform shimmer must NOT nuke paint_epoch at step {step}"
            );
            assert_eq!(
                fast.scroll_blit_hits,
                hits0 + step as u64 + 1,
                "leaf transform shimmer must stay on scroll_blit at step {step}"
            );
            // Compare fast retained scroll-blit framebuffer against an immediate full repaint
            // of the exact same tab state at the exact same animation timestamp!
            let saved_bufs = std::mem::take(&mut fast.retained_scroll_bufs);
            fast.paint(&mut ref_p, &mut fonts, vp, false);
            fast.retained_scroll_bufs = saved_bufs;
            assert_eq!(
                fast_p.pixels, ref_p.pixels,
                "transform shimmer scroll_blit diverged from full paint at step {step}"
            );
        }
    }

    #[test]
    fn scroll_blit_with_after_pseudo_shimmer_animation_matches_full_paint() {
        // Exact VK Video skeleton shimmer pattern: `position: relative; overflow: hidden`
        // host with `::after { content: ""; position: absolute; inset: 0; animation: ... }`
        // driving `transform: translateX(...)`. Must update in-place via `PseudoOrigin`,
        // avoid `view::publish`/relayout, keep `scroll_blit` at 100%, and pixel-match!
        let mut html = String::from(
            r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#0f172a;}
            @keyframes vkit { 0% { transform: translateX(-100%); } 100% { transform: translateX(100%); } }
            .nav{position:fixed;top:0;left:0;right:0;height:44px;background:#1e293b;z-index:50;}
            .side{position:fixed;top:44px;left:0;width:160px;bottom:0;background:#172033;z-index:40;}
            .feed{margin-left:160px;padding:56px 16px 24px 16px;}
            .skel{display:block;position:relative;height:72px;margin:12px 0;background:#1e293b;overflow:hidden;border-radius:8px;}
            .skel::after{content:"";position:absolute;top:0;right:0;bottom:0;left:0;background:#38bdf8;animation:vkit 400ms linear infinite;}
            </style></head><body>
            <div class="nav">Nav</div><div class="side">Side</div><div class="feed">"#,
        );
        for _ in 0..24 {
            html.push_str("<span class='skel'></span>");
        }
        html.push_str("</div></body></html>");
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/after-shimmer-blit").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 640.0, height: 420.0 };
        let mut fast = Tab::empty(67, url.clone(), http, &storage, vp.width, vp.height);
        fast.reduced_motion = false;
        fast.install_html_document(url, html, None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(640, 420);
        let mut ref_p = Painter::new(640, 420);
        fast.paint(&mut fast_p, &mut fonts, vp, false);
        let _ = fast.tick_input(&mut storage);
        fast.ensure_layout(&mut fonts);
        fast.paint(&mut fast_p, &mut fonts, vp, false);

        let epoch0 = fast.paint_epoch;
        let hits0 = fast.scroll_blit_hits;
        let tree_ptr0 = fast.layout.as_ref().map(|t| Rc::as_ptr(t) as usize);
        for (step, dy) in [80.0f32, 80.0, 64.0, -64.0].into_iter().enumerate() {
            std::thread::sleep(std::time::Duration::from_millis(25));
            fast.scroll_by(0.0, dy);
            let _ = fast.tick_input(&mut storage);
            assert!(
                !fast.needs_style_and_layout,
                "::after transform shimmer must NOT trigger full relayout at step {step}"
            );
            fast.ensure_layout(&mut fonts);
            fast.paint(&mut fast_p, &mut fonts, vp, false);
            assert_eq!(
                fast.paint_epoch, epoch0,
                "::after transform shimmer must NOT nuke paint_epoch at step {step}"
            );
            assert_eq!(
                fast.scroll_blit_hits,
                hits0 + step as u64 + 1,
                "::after transform shimmer must stay on scroll_blit at step {step}"
            );
            assert_eq!(
                fast.layout.as_ref().map(|t| Rc::as_ptr(t) as usize),
                tree_ptr0,
                "::after transform shimmer must update LayoutTree in place at step {step}"
            );
            let saved_bufs = std::mem::take(&mut fast.retained_scroll_bufs);
            fast.paint(&mut ref_p, &mut fonts, vp, false);
            fast.retained_scroll_bufs = saved_bufs;
            assert_eq!(
                fast_p.pixels, ref_p.pixels,
                "::after shimmer scroll_blit diverged from full paint at step {step}"
            );
        }
    }

    #[test]
    fn double_buffered_retained_scroll_buf_tracks_per_slot_localized_damage() {
        // Multi-process SHM alternates 2+ distinct Painter buffers across frames.
        // Localized hover & ::after shimmer damage must be recorded PER buffer slot
        // so painting into buffer A never drops damage still owed to buffer B!
        let html = r##"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;}
            a{display:block;height:36px;color:rgb(0,0,220);background:rgb(240,244,248);margin:4px 8px;}
            a:hover{color:rgb(220,0,0);background:rgb(255,230,230);}
            .spacer{height:900px;}
        </style></head><body>
            <a id="l1" href="#1">Link 1</a>
            <a id="l2" href="#2">Link 2</a>
            <a id="l3" href="#3">Link 3</a>
            <div class="spacer"></div>
        </body></html>"##;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/double-buf-damage").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 320.0, height: 240.0 };
        let mut tab = Tab::empty(68, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut buf_a = Painter::new(320, 240);
        let mut buf_b = Painter::new(320, 240);
        let mut ref_p = Painter::new(320, 240);

        // Prime BOTH SHM slots into `retained_scroll_bufs`.
        tab.paint(&mut buf_a, &mut fonts, vp, false);
        tab.paint(&mut buf_b, &mut fonts, vp, false);
        assert_eq!(tab.retained_scroll_bufs.len(), 2);
        let epoch0 = tab.paint_epoch;

        // Apply localized hover on `#l2`, paint into slot A, then scroll and paint into slot B.
        let l2 = tab.doc().unwrap().get_element_by_id("l2").unwrap();
        tab.interaction.hovered.insert(l2);
        tab.hover_changed_nodes.push(l2);
        tab.hover_style_dirty = true;
        tab.apply_hover_styles();
        assert_eq!(tab.paint_epoch, epoch0);
        assert!(tab.retained_scroll_bufs.iter().all(|e| e.pending_damage_nodes.contains(&l2)));

        tab.paint(&mut buf_a, &mut fonts, vp, false);
        let saved = std::mem::take(&mut tab.retained_scroll_bufs);
        tab.paint(&mut ref_p, &mut fonts, vp, false);
        tab.retained_scroll_bufs = saved;
        assert_eq!(buf_a.pixels, ref_p.pixels, "slot A diverged after localized hover");

        // Slot B MUST still remember `#l2` even after slot A painted!
        tab.scroll_by(0.0, 20.0);
        tab.paint(&mut buf_b, &mut fonts, vp, false);
        let saved = std::mem::take(&mut tab.retained_scroll_bufs);
        tab.paint(&mut ref_p, &mut fonts, vp, false);
        tab.retained_scroll_bufs = saved;
        assert_eq!(buf_b.pixels, ref_p.pixels, "slot B dropped localized hover damage (30 Hz flicker)");
    }

    #[test]
    fn scroll_blit_fractional_zoom_and_content_box_fixed_bar_match_full_paint() {
        // 1) Fractional zoom (1.25) + fractional fixed sidebar (`120.4px`) & navbar (`41.4px`):
        //    must repaint fractional seam strips cleanly with zero 1px frozen border!
        let mut html = String::from(
            r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#f8fafc;}
            .nav{position:fixed;top:0;left:0;right:0;height:41.4px;background:#1e3a8a;z-index:30;}
            .side{position:fixed;top:41.4px;left:0;width:120.4px;bottom:0;background:#0f172a;z-index:20;}
            .feed{margin-left:120.4px;padding-top:44px;}
            .row{height:38px;margin:4px 0;background:linear-gradient(90deg,#ef4444,#22c55e);}
            </style></head><body><div class="nav">N</div><div class="side">S</div><div class="feed">"#,
        );
        for i in 0..30 {
            html.push_str(&format!("<div class='row'>Row {i}</div>"));
        }
        html.push_str("</div></body></html>");
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/frac-zoom-fixed").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 500.0, height: 360.0 };
        let mut tab = Tab::empty(69, url.clone(), http.clone(), &storage, vp.width, vp.height);
        tab.install_html_document(url, html, None, None, &mut storage);
        tab.set_zoom(1.25);
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(500, 360);
        let mut ref_p = Painter::new(500, 360);
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let hits0 = tab.scroll_blit_hits;
        for (idx, dy) in [48.0f32, 60.0, -36.0].into_iter().enumerate() {
            tab.scroll_by(0.0, dy);
            tab.paint(&mut fast_p, &mut fonts, vp, false);
            assert_eq!(tab.scroll_blit_hits, hits0 + idx as u64 + 1);
            let saved = std::mem::take(&mut tab.retained_scroll_bufs);
            tab.paint(&mut ref_p, &mut fonts, vp, false);
            tab.retained_scroll_bufs = saved;
            assert_eq!(
                fast_p.pixels, ref_p.pixels,
                "fractional zoom fixed-bar seam mismatch at step {idx}"
            );
        }

        // 2) `position: fixed` bar with `background-clip: content-box` and non-zero padding
        //    has transparent padding edges and MUST NOT be trimmed out of `scroll_subrect`!
        let html2 = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;}
            .bar{position:fixed;top:0;left:0;right:0;height:40px;padding:10px;
                 background:#1e3a8a;background-clip:content-box;z-index:20;}
            .row{height:40px;background:#ef4444;margin:10px 0;}
        </style></head><body><div class="bar">Clip</div>
            <div class="row"></div><div class="row"></div><div class="row"></div>
            <div class="row"></div><div class="row"></div><div class="row"></div>
            <div class="row"></div><div class="row"></div><div class="row"></div>
            <div class="row"></div><div class="row"></div><div class="row"></div>
        </body></html>"#;
        let url2 = Url::parse("https://example.test/bg-clip-fixed").unwrap();
        let mut tab2 = Tab::empty(70, url2.clone(), http, &storage, 400.0, 300.0);
        tab2.install_html_document(url2, html2.to_string(), None, None, &mut storage);
        let vp2 = Rect { x: 0.0, y: 0.0, width: 400.0, height: 300.0 };
        let mut p2 = Painter::new(400, 300);
        let mut ref2 = Painter::new(400, 300);
        tab2.paint(&mut p2, &mut fonts, vp2, false);
        let plan = tab2.layout.as_ref().unwrap().scroll_blit_fixed_plan(0.0, 0.0, None).unwrap();
        assert_eq!(plan.scroll_subrect.y, 0.0, "background-clip:content-box fixed bar must not be trimmed");
        tab2.scroll_by(0.0, 50.0);
        tab2.paint(&mut p2, &mut fonts, vp2, false);
        let saved = std::mem::take(&mut tab2.retained_scroll_bufs);
        tab2.paint(&mut ref2, &mut fonts, vp2, false);
        tab2.retained_scroll_bufs = saved;
        assert_eq!(p2.pixels, ref2.pixels);
    }

    #[test]
    fn unclipped_wrapper_opacity_and_single_axis_overflow_do_not_leave_ghosts() {
        // 1) Unclipped wrapper animating `opacity` with an overflowing positioned child:
        //    must NOT localize damage only to the wrapper's border box.
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;}
            @keyframes fade { from { opacity: 0.2; } to { opacity: 1.0; } }
            @keyframes slide { from { transform: translateY(0px); } to { transform: translateY(40px); } }
            #wrap{position:relative;width:40px;height:40px;margin:20px;background:#3b82f6;
                  animation:fade 120ms linear infinite;}
            #overflow-child{position:absolute;left:90px;top:90px;width:60px;height:60px;background:#dc2626;}
            #single-axis{position:relative;width:60px;height:40px;margin:20px;overflow-x:clip;overflow-y:visible;
                         background:#10b981;animation:slide 120ms linear infinite;}
            #tall-child{height:120px;background:#f59e0b;}
        </style></head><body>
            <div id="wrap"><div id="overflow-child"></div></div>
            <div id="single-axis"><div id="tall-child"></div></div>
        </body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/unclipped-anim-ghost").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 320.0, height: 320.0 };
        let mut tab = Tab::empty(71, url.clone(), http, &storage, vp.width, vp.height);
        tab.reduced_motion = false;
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(320, 320);
        let mut ref_p = Painter::new(320, 320);
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let _ = tab.tick_input(&mut storage);
        tab.ensure_layout(&mut fonts);
        tab.paint(&mut fast_p, &mut fonts, vp, false);

        let single_id = tab.doc().unwrap().get_element_by_id("single-axis").unwrap();
        assert!(
            !tab.layout.as_ref().unwrap().node_is_leaf_or_clipped(single_id),
            "single-axis overflow-x:hidden / overflow-y:visible must NOT be treated as clipped"
        );
        let wrap_id = tab.doc().unwrap().get_element_by_id("wrap").unwrap();
        assert!(
            !tab.layout.as_ref().unwrap().node_is_leaf_or_clipped(wrap_id),
            "unclipped wrapper with child must NOT be treated as leaf/clipped"
        );

        for step in 0..3 {
            std::thread::sleep(std::time::Duration::from_millis(25));
            let _ = tab.tick_input(&mut storage);
            tab.ensure_layout(&mut fonts);
            tab.paint(&mut fast_p, &mut fonts, vp, false);
            let saved = std::mem::take(&mut tab.retained_scroll_bufs);
            tab.paint(&mut ref_p, &mut fonts, vp, false);
            tab.retained_scroll_bufs = saved;
            assert_eq!(
                fast_p.pixels, ref_p.pixels,
                "unclipped opacity / single-axis overflow animation left ghost pixels at step {step}"
            );
        }
    }

    #[test]
    fn animated_inline_svg_evicts_svg_cache_and_updates_pixels() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;}
            @keyframes dash { 0% { stroke-dashoffset: 0; } 100% { stroke-dashoffset: 120; } }
            svg{display:block;width:100px;height:100px;overflow:hidden;}
            #ring{fill:none;stroke:rgb(220,20,20);stroke-width:10;stroke-dasharray:60 120;
                  animation:dash 200ms linear infinite;}
        </style></head><body>
            <svg id="s" viewBox="0 0 100 100"><circle id="ring" cx="50" cy="50" r="35"/></svg>
        </body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/animated-svg").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 140.0, height: 140.0 };
        let mut tab = Tab::empty(72, url.clone(), http, &storage, vp.width, vp.height);
        tab.reduced_motion = false;
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut p1 = Painter::new(140, 140);
        let mut p2 = Painter::new(140, 140);
        let mut ref_p = Painter::new(140, 140);

        tab.paint(&mut p1, &mut fonts, vp, false);
        let _ = tab.tick_input(&mut storage);
        tab.ensure_layout(&mut fonts);
        tab.paint(&mut p1, &mut fonts, vp, false);
        assert!(!tab.svg_cache.is_empty(), "inline svg should populate svg_cache");

        // Advance animation past ~60ms so stroke-dashoffset visibly rotates the arc.
        std::thread::sleep(std::time::Duration::from_millis(65));
        let _ = tab.tick_input(&mut storage);
        tab.ensure_layout(&mut fonts);
        tab.paint(&mut p2, &mut fonts, vp, false);
        assert_ne!(
            p1.pixels, p2.pixels,
            "animated inline <svg> must evict svg_cache and visually advance"
        );

        let saved = std::mem::take(&mut tab.retained_scroll_bufs);
        tab.svg_cache.clear();
        tab.svg_cache_fingerprints.clear();
        tab.paint(&mut ref_p, &mut fonts, vp, false);
        tab.retained_scroll_bufs = saved;
        assert_eq!(p2.pixels, ref_p.pixels, "animated inline <svg> diverged from fresh raster");
    }

    #[test]
    fn overflowing_pseudo_background_image_decode_repaints_outside_host() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;}
            #host{position:relative;width:40px;height:40px;background:#3b82f6;}
            #host::after{content:"";position:absolute;left:100px;top:0;width:40px;height:40px;
                         background-image:url(https://example.test/badge.png);background-size:cover;}
        </style></head><body><div id="host"></div></body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/overflow-pseudo-img").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 200.0, height: 100.0 };
        let mut tab = Tab::empty(73, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(200, 100);
        let mut ref_p = Painter::new(200, 100);
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let epoch0 = tab.paint_epoch;

        let mut red = RgbaImage::new(40, 40);
        for px in red.data.chunks_exact_mut(4) {
            px.copy_from_slice(&[255, 0, 0, 255]);
        }
        tab.decoded_image(
            "https://example.test/badge.png".into(),
            Some(ImageResource::from(red)),
        );
        assert_ne!(
            tab.paint_epoch, epoch0,
            "unclipped overflowing ::after background decode must invalidate retained buffers"
        );
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let saved = std::mem::take(&mut tab.retained_scroll_bufs);
        tab.paint(&mut ref_p, &mut fonts, vp, false);
        tab.retained_scroll_bufs = saved;
        assert_eq!(fast_p.pixels, ref_p.pixels);
        assert_eq!(
            fast_p.pixels[10 * 200 + 115],
            0xFF_FF_00_00,
            "overflowing ::after image pixels outside host border box must paint red"
        );
    }

    #[test]
    fn svg_fingerprint_evicts_oversized_subtrees_and_tracks_inherited_font_size() {
        // 1. Oversized inline SVG (>512 nodes) returns `None` from `svg_subtree_fingerprint`
        //    so `ensure_layout` conservatively evicts its cached raster.
        let mut big = String::from(
            r#"<!doctype html><html><body style="margin:0"><svg id="big" width="120" height="80" viewBox="0 0 120 80">"#,
        );
        for i in 0..540 {
            big.push_str(&format!(
                "<rect id='r{i}' x='0' y='0' width='10' height='10' fill='rgb(0,0,255)'/>"
            ));
        }
        big.push_str("</svg></body></html>");
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/big-svg").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 160.0, height: 120.0 };
        let mut tab = Tab::empty(74, url.clone(), http.clone(), &storage, vp.width, vp.height);
        tab.install_html_document(url, big, None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut p1 = Painter::new(160, 120);
        let mut p2 = Painter::new(160, 120);
        tab.paint(&mut p1, &mut fonts, vp, false);
        let big_id = tab.doc().unwrap().get_element_by_id("big").unwrap();
        assert_eq!(
            svg_subtree_fingerprint(tab.doc().unwrap(), &tab.styles, big_id),
            None,
            "SVG exceeding 512-node traversal cap must return None"
        );
        let _ = tab.js.as_mut().unwrap().eval_script(
            "document.getElementById('r535').setAttribute('width','120'); \
             document.getElementById('r535').setAttribute('height','80'); \
             document.getElementById('r535').setAttribute('fill','rgb(255,0,0)');",
        );
        tab.needs_style_and_layout = true;
        tab.ensure_layout(&mut fonts);
        tab.paint(&mut p2, &mut fonts, vp, false);
        assert_ne!(p1.pixels, p2.pixels, "oversized SVG mutation past node 512 must repaint");

        // 2. Inherited `font-size` change from ancestor class updates SVG `<text>` fingerprint & pixels.
        let txt_html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;}
            #wrap{font-size:10px;}
            #wrap.big{font-size:48px;}
        </style></head><body>
            <div id="wrap"><svg id="t" width="160" height="80" viewBox="0 0 160 80">
                <text x="10" y="55" fill="rgb(0,0,0)">Hi</text>
            </svg></div>
        </body></html>"#;
        let url2 = Url::parse("https://example.test/svg-font-size").unwrap();
        let mut tab2 = Tab::empty(75, url2.clone(), http, &storage, vp.width, vp.height);
        tab2.install_html_document(url2, txt_html.to_string(), None, None, &mut storage);
        let mut tp1 = Painter::new(160, 120);
        let mut tp2 = Painter::new(160, 120);
        tab2.paint(&mut tp1, &mut fonts, vp, false);
        let svg_id = tab2.doc().unwrap().get_element_by_id("t").unwrap();
        let fp1 = svg_subtree_fingerprint(tab2.doc().unwrap(), &tab2.styles, svg_id).unwrap();
        let _ = tab2
            .js
            .as_mut()
            .unwrap()
            .eval_script("document.getElementById('wrap').className = 'big';");
        tab2.needs_style_and_layout = true;
        tab2.ensure_layout(&mut fonts);
        let fp2 = svg_subtree_fingerprint(tab2.doc().unwrap(), &tab2.styles, svg_id).unwrap();
        assert_ne!(fp1, fp2, "inherited font-size change must change SVG subtree fingerprint");
        tab2.paint(&mut tp2, &mut fonts, vp, false);
        assert_ne!(tp1.pixels, tp2.pixels, "inherited font-size change must re-rasterize SVG <text>");
    }

    #[test]
    fn propagated_body_background_image_decode_invalidates_retained_buffers() {
        let html = r#"<!doctype html><html><head><style>
            html{margin:0;padding:0;background:transparent;}
            body{margin:0;padding:0;height:30px;background-image:url(https://example.test/canvas-bg.png);background-repeat:repeat;}
        </style></head><body></body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/body-bg").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 200.0, height: 120.0 };
        let mut tab = Tab::empty(76, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(200, 120);
        let mut ref_p = Painter::new(200, 120);
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let epoch0 = tab.paint_epoch;

        let mut red = RgbaImage::new(16, 16);
        for px in red.data.chunks_exact_mut(4) {
            px.copy_from_slice(&[255, 0, 0, 255]);
        }
        tab.decoded_image(
            "https://example.test/canvas-bg.png".into(),
            Some(ImageResource::from(red)),
        );
        assert_ne!(
            tab.paint_epoch, epoch0,
            "propagated <body> canvas background decode must invalidate retained buffers"
        );
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let saved = std::mem::take(&mut tab.retained_scroll_bufs);
        tab.paint(&mut ref_p, &mut fonts, vp, false);
        tab.retained_scroll_bufs = saved;
        assert_eq!(fast_p.pixels, ref_p.pixels);
        assert_eq!(
            fast_p.pixels[90 * 200 + 100],
            0xFF_FF_00_00,
            "propagated <body> canvas background below body's 30px border box must paint red"
        );
    }

    #[test]
    fn svg_fingerprint_tracks_cross_svg_gradient_and_clip_resources() {
        let html = r##"<!doctype html><html><body style="margin:0;background:#fff">
            <svg id="defs_svg" width="0" height="0">
                <defs>
                    <linearGradient id="g1">
                        <stop id="s1" offset="0%" stop-color="rgb(0,0,255)"/>
                        <stop id="s2" offset="100%" stop-color="rgb(0,0,255)"/>
                    </linearGradient>
                </defs>
            </svg>
            <svg id="icon" width="80" height="80" viewBox="0 0 80 80">
                <rect x="0" y="0" width="80" height="80" fill="url(#g1)"/>
            </svg>
        </body></html>"##;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/svg-cross-ref").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 120.0, height: 120.0 };
        let mut tab = Tab::empty(77, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut p1 = Painter::new(120, 120);
        let mut p2 = Painter::new(120, 120);
        tab.paint(&mut p1, &mut fonts, vp, false);
        let icon_id = tab.doc().unwrap().get_element_by_id("icon").unwrap();
        let fp1 = svg_subtree_fingerprint(tab.doc().unwrap(), &tab.styles, icon_id).unwrap();

        let _ = tab.js.as_mut().unwrap().eval_script(
            "document.getElementById('s1').setAttribute('stop-color','rgb(255,0,0)'); \
             document.getElementById('s2').setAttribute('stop-color','rgb(255,0,0)');",
        );
        tab.needs_style_and_layout = true;
        tab.ensure_layout(&mut fonts);
        let fp2 = svg_subtree_fingerprint(tab.doc().unwrap(), &tab.styles, icon_id).unwrap();
        assert_ne!(
            fp1, fp2,
            "mutating cross-SVG <linearGradient> stop must change referencing SVG's fingerprint"
        );
        tab.paint(&mut p2, &mut fonts, vp, false);
        assert_ne!(
            p1.pixels, p2.pixels,
            "mutating cross-SVG <linearGradient> must evict svg_cache and re-rasterize #icon"
        );
    }

    #[test]
    fn filtered_visible_iframe_disables_retained_scroll_blit() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;}
            #f{display:block;width:120px;height:80px;border:0;filter:blur(1px);}
            #tall{height:1200px;background:linear-gradient(#eee,#ccc);}
        </style></head><body>
            <iframe id="f"></iframe>
            <div id="tall"></div>
        </body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/filtered-iframe").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 200.0, height: 200.0 };
        let mut tab = Tab::empty(78, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        tab.ensure_layout(&mut fonts);
        let fid = tab.doc().unwrap().get_element_by_id("f").unwrap();
        let mut surface = RgbaImage::new(120, 80);
        for px in surface.data.chunks_exact_mut(4) {
            px.copy_from_slice(&[0, 128, 255, 255]);
        }
        tab.frames.surfaces.insert(fid, surface);
        assert_eq!(
            tab.layout.as_ref().unwrap().node_viewport_rect(fid, 0.0, 0.0, None),
            None,
            "filtered iframe must return None from node_viewport_rect"
        );
        let mut painter = Painter::new(200, 200);
        tab.paint(&mut painter, &mut fonts, vp, false);
        assert!(
            tab.retained_scroll_bufs.is_empty(),
            "filtered visible iframe must conservatively disable retained scroll buffer population"
        );
        let hits0 = tab.scroll_blit_hits();
        tab.scroll_by(0.0, 20.0);
        tab.paint(&mut painter, &mut fonts, vp, false);
        assert_eq!(
            tab.scroll_blit_hits(),
            hits0,
            "scrolling while filtered iframe is active must not use retained scroll_blit"
        );
    }

    #[test]
    fn inner_scrollport_inside_filtered_ancestor_skips_scroll_blit_and_matches_full_paint() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#111827;}
            #wrap{margin:20px;filter:blur(4px);}
            #box{width:160px;height:120px;overflow-y:auto;background:#ffffff;}
            .band{height:60px;}
            .a{background:#ef4444;}
            .b{background:#3b82f6;}
            .c{background:#10b981;}
            .d{background:#f59e0b;}
        </style></head><body>
            <div id="wrap"><div id="box">
                <div class="band a"></div><div class="band b"></div>
                <div class="band c"></div><div class="band d"></div>
                <div class="band a"></div><div class="band b"></div>
            </div></div>
        </body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/filtered-inner-scroll").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 220.0, height: 180.0 };
        let mut tab = Tab::empty(79, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(220, 180);
        let mut ref_p = Painter::new(220, 180);
        tab.paint(&mut fast_p, &mut fonts, vp, false);

        let box_id = tab.doc().unwrap().get_element_by_id("box").unwrap();
        assert!(
            tab.layout
                .as_ref()
                .unwrap()
                .inner_scroll_blit_spec(box_id, 0.0, 0.0, None)
                .is_none(),
            "inner scrollport inside a filtered ancestor must reject inner_scroll_blit_spec"
        );
        let hits0 = tab.scroll_blit_hits();
        tab.scroll_at(vp, 80.0, 80.0, 0.0, 40.0);
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        assert_eq!(
            tab.scroll_blit_hits(),
            hits0,
            "inner scroll inside a filtered ancestor must not use scroll_blit"
        );
        let saved = std::mem::take(&mut tab.retained_scroll_bufs);
        tab.paint(&mut ref_p, &mut fonts, vp, false);
        tab.retained_scroll_bufs = saved;
        assert_eq!(
            fast_p.pixels, ref_p.pixels,
            "inner scroll inside a filtered ancestor must match fresh full paint bit-for-bit"
        );
    }

    #[test]
    fn propagated_body_background_animation_updates_full_canvas() {
        let html = r#"<!doctype html><html><head><style>
            html{margin:0;padding:0;background:transparent;}
            @keyframes bg { 0% { background-color: rgb(0,0,255); } 50% { background-color: rgb(255,0,0); } 100% { background-color: rgb(0,0,255); } }
            body{margin:0;padding:0;height:30px;animation:bg 160ms linear infinite;}
        </style></head><body></body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/body-bg-anim").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 200.0, height: 120.0 };
        let mut tab = Tab::empty(80, url.clone(), http, &storage, vp.width, vp.height);
        tab.reduced_motion = false;
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(200, 120);
        let mut ref_p = Painter::new(200, 120);

        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let _ = tab.tick_input(&mut storage);
        tab.ensure_layout(&mut fonts);
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let below_body_before = fast_p.pixels[90 * 200 + 100];

        std::thread::sleep(std::time::Duration::from_millis(65));
        let _ = tab.tick_input(&mut storage);
        tab.ensure_layout(&mut fonts);
        tab.paint(&mut fast_p, &mut fonts, vp, false);

        let saved = std::mem::take(&mut tab.retained_scroll_bufs);
        tab.paint(&mut ref_p, &mut fonts, vp, false);
        tab.retained_scroll_bufs = saved;
        assert_eq!(
            fast_p.pixels, ref_p.pixels,
            "animated propagated <body> background must match fresh full paint across whole canvas"
        );
        assert_ne!(
            fast_p.pixels[90 * 200 + 100],
            below_body_before,
            "canvas pixels below 30px <body> border box must update with animated background"
        );
    }

    #[test]
    fn dedicated_worker_messages_progress_during_sustained_scroll_ticks() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;height:4000px;background:#fff;}
        </style></head><body>
            <script>
                window.__msgs = [];
                const blob = new Blob([
                    "self.postMessage('from-worker-1'); self.postMessage('from-worker-2');"
                ], { type: 'application/javascript' });
                const w = new Worker(URL.createObjectURL(blob));
                w.onmessage = e => { window.__msgs.push(e.data); };
            </script>
        </body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/worker-scroll").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 400.0, height: 300.0 };
        let mut tab = Tab::empty(81, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        tab.ensure_layout(&mut fonts);

        let read_msgs = |tab: &mut Tab| -> String {
            let js = tab.js.as_mut().unwrap();
            let v = js.eval_script("window.__msgs.join(',')").unwrap();
            js.val_to_string(&v)
        };
        let start = std::time::Instant::now();
        let mut i = 0usize;
        while start.elapsed() < std::time::Duration::from_secs(3) {
            let dy = if i % 2 == 0 { 40.0 } else { -20.0 };
            i += 1;
            tab.scroll_at(vp, 100.0, 100.0, 0.0, dy);
            let _ = tab.tick_input(&mut storage);
            if read_msgs(&mut tab) == "from-worker-1,from-worker-2" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            read_msgs(&mut tab),
            "from-worker-1,from-worker-2",
            "dedicated worker messages must keep progressing during sustained tick_input scrolling"
        );
    }

    #[test]
    fn inner_scrollport_with_higher_z_sibling_box_shadow_overlap_skips_scroll_blit() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;position:relative;}
            #sc{width:160px;height:140px;overflow-y:auto;background:#ffffff;}
            .band{height:50px;}
            .a{background:#fde68a;}
            .b{background:#bfdbfe;}
            .c{background:#bbf7d0;}
            #sib{position:absolute;left:180px;top:30px;width:40px;height:40px;z-index:10;
                 background:#111827;box-shadow:-60px 0 8px 4px rgba(0,0,0,0.85);}
        </style></head><body>
            <div id="sc">
                <div class="band a"></div><div class="band b"></div>
                <div class="band c"></div><div class="band a"></div>
                <div class="band b"></div><div class="band c"></div>
            </div>
            <div id="sib"></div>
        </body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/sibling-shadow-inner").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 240.0, height: 180.0 };
        let mut tab = Tab::empty(82, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(240, 180);
        let mut ref_p = Painter::new(240, 180);
        tab.paint(&mut fast_p, &mut fonts, vp, false);

        let sc_id = tab.doc().unwrap().get_element_by_id("sc").unwrap();
        assert!(
            tab.layout
                .as_ref()
                .unwrap()
                .inner_scroll_blit_spec(sc_id, 0.0, 0.0, None)
                .is_none(),
            "higher-z sibling casting outset box-shadow into scrollport must reject inner_scroll_blit_spec"
        );
        tab.scroll_at(vp, 60.0, 60.0, 0.0, 40.0);
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let saved = std::mem::take(&mut tab.retained_scroll_bufs);
        tab.paint(&mut ref_p, &mut fonts, vp, false);
        tab.retained_scroll_bufs = saved;
        assert_eq!(
            fast_p.pixels, ref_p.pixels,
            "inner scroll under sibling box-shadow must match fresh full paint bit-for-bit"
        );
    }

    #[test]
    fn inner_scrollport_with_stationary_abspos_descendant_skips_scroll_blit() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;position:relative;}
            #sc{width:160px;height:140px;overflow-y:auto;background:#ffffff;}
            .band{height:50px;}
            .a{background:#fde68a;}
            .b{background:#bfdbfe;}
            .c{background:#bbf7d0;}
            #badge{position:absolute;left:20px;top:20px;width:40px;height:40px;background:#ef4444;}
        </style></head><body>
            <div id="sc">
                <div class="band a"></div><div class="band b"></div>
                <div class="band c"></div><div class="band a"></div>
                <div class="band b"></div><div class="band c"></div>
                <div id="badge"></div>
            </div>
        </body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/static-scroller-abspos-badge").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 200.0, height: 180.0 };
        let mut tab = Tab::empty(83, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(200, 180);
        let mut ref_p = Painter::new(200, 180);
        tab.paint(&mut fast_p, &mut fonts, vp, false);

        let sc_id = tab.doc().unwrap().get_element_by_id("sc").unwrap();
        assert!(
            tab.layout
                .as_ref()
                .unwrap()
                .inner_scroll_blit_spec(sc_id, 0.0, 0.0, None)
                .is_none(),
            "static scroller with stationary abspos descendant anchored outside scroller must reject inner_scroll_blit_spec"
        );
        tab.scroll_at(vp, 80.0, 80.0, 0.0, 45.0);
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let saved = std::mem::take(&mut tab.retained_scroll_bufs);
        tab.paint(&mut ref_p, &mut fonts, vp, false);
        tab.retained_scroll_bufs = saved;
        assert_eq!(
            fast_p.pixels, ref_p.pixels,
            "inner scroll under stationary abspos descendant must match fresh full paint bit-for-bit"
        );
    }

    #[test]
    fn sustained_scroll_services_dynamic_scripts_and_due_timers_after_busy_frames() {
        let html = r#"<!doctype html><body style="height:4000px">
            <script>
                window.loaded = 0;
                window.fired = 0;
                function spin() {
                    const begin = performance.now();
                    while (performance.now() - begin < 5) {}
                    requestAnimationFrame(spin);
                }
                requestAnimationFrame(spin);
            </script>"#;
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("https://example.test/scroll-continuation").unwrap();
        let mut tab = Tab::empty(18, url.clone(), HttpClient::new(), &storage, 400., 300.);
        tab.install_html_document(url, html.into(), None, None, &mut storage);
        tab.tick(&mut storage);
        tab.js.as_mut().unwrap().eval_script(r#"
            const script = document.createElement('script');
            script.async = false;
            script.src = 'data:text/javascript,window.loaded%2B%2B';
            document.body.appendChild(script);
            setTimeout(() => window.fired++, 0);
        "#).unwrap();
        tab.tick_input_frame(&mut storage, true);
        let read_str = |tab: &mut Tab, expr: &str| {
            let js = tab.js.as_mut().unwrap();
            let value = js.eval_script(expr).unwrap();
            js.val_to_string(&value)
        };
        assert_eq!(read_str(&mut tab, "String(window.fired)"), "0");
        for _ in 0..100 {
            tab.scroll_by(0., 5.);
            tab.tick_input(&mut storage);
            if read_str(&mut tab, "String(loaded)+'/'+fired") == "1/1" { return; }
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        assert_eq!(read_str(&mut tab, "String(loaded)+'/'+fired"), "1/1");
    }

    #[test]
    fn fetch_response_progresses_during_sustained_scroll_with_busy_raf() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;height:4000px;background:#fff;}
        </style></head><body>
            <script>
                window.__fetched = '';
                window.__rafs = 0;
                function spinRaf() {
                    window.__rafs++;
                    const t0 = performance.now();
                    while (performance.now() - t0 < 4.5) {}
                    requestAnimationFrame(spinRaf);
                }
                requestAnimationFrame(spinRaf);
                const u = URL.createObjectURL(new Blob(['fetch-ok'], { type: 'text/plain' }));
                fetch(u).then(r => r.text()).then(t => { window.__fetched = t; });
            </script>
        </body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/busy-raf-fetch").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 400.0, height: 300.0 };
        let mut tab = Tab::empty(84, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        tab.ensure_layout(&mut fonts);

        let read_str = |tab: &mut Tab, expr: &str| -> String {
            let js = tab.js.as_mut().unwrap();
            let v = js.eval_script(expr).unwrap();
            js.val_to_string(&v)
        };
        let start = std::time::Instant::now();
        let mut i = 0usize;
        while start.elapsed() < std::time::Duration::from_secs(3) {
            let dy = if i % 2 == 0 { 40.0 } else { -20.0 };
            i += 1;
            tab.scroll_at(vp, 100.0, 100.0, 0.0, dy);
            let _ = tab.tick_input(&mut storage);
            if read_str(&mut tab, "window.__fetched") == "fetch-ok" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            read_str(&mut tab, "window.__fetched"),
            "fetch-ok",
            "fetch() response must complete during sustained scroll ticks even when recurring rAF exceeds 4ms"
        );
        let rafs: usize = read_str(&mut tab, "String(window.__rafs)").parse().unwrap();
        assert!(rafs >= 1, "busy rAF should have executed during the scroll loop");
    }

    #[test]
    fn intersection_observer_progresses_during_sustained_scroll_with_busy_raf() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;height:4000px;background:#fff;}
            #sentinel{position:absolute;top:520px;left:20px;width:80px;height:40px;background:#10b981;}
        </style></head><body>
            <div id="sentinel"></div>
            <script>
                window.__obsHits = 0;
                window.__rafs = 0;
                function spinRaf() {
                    window.__rafs++;
                    const t0 = performance.now();
                    while (performance.now() - t0 < 4.5) {}
                    requestAnimationFrame(spinRaf);
                }
                requestAnimationFrame(spinRaf);
                new IntersectionObserver(entries => {
                    for (const e of entries) {
                        if (e.isIntersecting) window.__obsHits++;
                    }
                }).observe(document.getElementById('sentinel'));
            </script>
        </body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/busy-raf-observer").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 400.0, height: 300.0 };
        let mut tab = Tab::empty(85, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        tab.ensure_layout(&mut fonts);

        let read_usize = |tab: &mut Tab, expr: &str| -> usize {
            let js = tab.js.as_mut().unwrap();
            let v = js.eval_script(expr).unwrap();
            js.val_to_string(&v).parse().unwrap()
        };
        tab.scroll_at(vp, 100.0, 100.0, 0.0, 420.0);
        for _ in 0..8 {
            tab.scroll_at(vp, 100.0, 100.0, 0.0, 10.0);
            let _ = tab.tick_input(&mut storage);
            if read_usize(&mut tab, "String(window.__obsHits)") >= 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        assert!(
            read_usize(&mut tab, "String(window.__obsHits)") >= 1,
            "IntersectionObserver must deliver notifications during sustained scroll ticks even when recurring rAF exceeds 4ms"
        );
        assert!(
            read_usize(&mut tab, "String(window.__rafs)") >= 1,
            "busy rAF should have executed during the scroll loop"
        );
    }

    #[test]
    fn round_robin_worker_delivery_prevents_starvation_during_scroll() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;height:4000px;background:#fff;}
        </style></head><body>
            <script>
                window.__w1 = 0;
                window.__w2 = 0;
                const noisy = new Worker(URL.createObjectURL(new Blob([
                    "for (let i = 0; i < 64; i++) self.postMessage(i);"
                ], { type: 'application/javascript' })));
                noisy.onmessage = () => { window.__w1++; };
                const peer = new Worker(URL.createObjectURL(new Blob([
                    "self.postMessage('peer-ok');"
                ], { type: 'application/javascript' })));
                peer.onmessage = e => { if (e.data === 'peer-ok') window.__w2++; };
            </script>
        </body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/rr-workers-scroll").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 400.0, height: 300.0 };
        let mut tab = Tab::empty(86, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        tab.ensure_layout(&mut fonts);

        // Let both worker threads enqueue their output before the first budgeted scroll tick.
        std::thread::sleep(std::time::Duration::from_millis(120));
        let read_usize = |tab: &mut Tab, expr: &str| -> usize {
            let js = tab.js.as_mut().unwrap();
            let v = js.eval_script(expr).unwrap();
            js.val_to_string(&v).parse().unwrap()
        };
        let mut saw_peer_before_noisy_finished = false;
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(3) {
            tab.scroll_at(vp, 100.0, 100.0, 0.0, 20.0);
            let _ = tab.tick_input(&mut storage);
            let w1 = read_usize(&mut tab, "String(window.__w1)");
            let w2 = read_usize(&mut tab, "String(window.__w2)");
            if w2 >= 1 && w1 < 64 {
                saw_peer_before_noisy_finished = true;
                break;
            }
            if w2 >= 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            saw_peer_before_noisy_finished,
            "round-robin budgeted worker drain must deliver second worker's message before noisy first worker drains all 64 messages"
        );
    }

    #[test]
    fn hover_opacity_on_unclipped_container_repaints_overflowing_child() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;}
            #card{position:relative;width:40px;height:40px;background:#3b82f6;opacity:1;}
            #card:hover{opacity:0.25;}
            #badge{position:absolute;left:100px;top:0;width:40px;height:40px;background:#ef4444;}
        </style></head><body>
            <div id="card"><div id="badge"></div></div>
        </body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/hover-opacity-overflow").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 200.0, height: 100.0 };
        let mut tab = Tab::empty(87, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(200, 100);
        let mut ref_p = Painter::new(200, 100);
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let badge_before = fast_p.pixels[20 * 200 + 120];
        assert_eq!(badge_before, 0xFF_EF_44_44);

        let _ = tab.handle_mouse_move(vp, 20.0, 20.0, Modifiers::default(), &mut fonts);
        tab.apply_hover_styles();
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let saved = std::mem::take(&mut tab.retained_scroll_bufs);
        tab.paint(&mut ref_p, &mut fonts, vp, false);
        tab.retained_scroll_bufs = saved;
        assert_eq!(
            fast_p.pixels, ref_p.pixels,
            "hover opacity change on unclipped container must match full repaint bit-for-bit"
        );
        assert_ne!(
            fast_p.pixels[20 * 200 + 120],
            badge_before,
            "overflowing abspos child outside #card border box must repaint with hovered opacity"
        );
    }

    #[test]
    fn svg_fingerprint_distinguishes_px_and_percent_stroke_width_and_dash() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;}
            #wrap line{stroke:#ef4444;stroke-width:10px;stroke-dasharray:10px 10px;stroke-dashoffset:10px;}
            #wrap.pct line{stroke-width:10%;stroke-dasharray:10% 10%;stroke-dashoffset:10%;}
        </style></head><body>
            <div id="wrap"><svg id="ic" width="200" height="200" viewBox="0 0 200 200">
                <line x1="0" y1="100" x2="200" y2="100" />
            </svg></div>
        </body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/svg-length-units").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 220.0, height: 220.0 };
        let mut tab = Tab::empty(88, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(220, 220);
        let mut ref_p = Painter::new(220, 220);
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let svg_id = tab.doc().unwrap().get_element_by_id("ic").unwrap();
        let fp_px = svg_subtree_fingerprint(tab.doc().unwrap(), &tab.styles, svg_id).unwrap();
        let px_before = fast_p.pixels.clone();

        tab.js
            .as_mut()
            .unwrap()
            .eval_script("document.getElementById('wrap').className = 'pct';")
            .unwrap();
        tab.needs_style_and_layout = true;
        tab.ensure_layout(&mut fonts);
        let fp_pct = svg_subtree_fingerprint(tab.doc().unwrap(), &tab.styles, svg_id).unwrap();
        assert_ne!(
            fp_px, fp_pct,
            "SVG fingerprint must distinguish 10px from 10% stroke lengths"
        );
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        tab.svg_cache.clear();
        tab.svg_cache_fingerprints.clear();
        tab.retained_scroll_bufs.clear();
        tab.paint(&mut ref_p, &mut fonts, vp, false);
        assert_eq!(
            fast_p.pixels, ref_p.pixels,
            "cached SVG must invalidate and match fresh rasterization when switching 10px -> 10%"
        );
        assert_ne!(
            fast_p.pixels, px_before,
            "switching stroke-width 10px -> 10% on 200x200 SVG must visibly widen the stroke"
        );
    }

    #[test]
    fn animation_lifecycle_events_deliver_during_busy_scroll_listener() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;height:6000px;background:#fff;}
            @keyframes fade { from { opacity: 0.2; } to { opacity: 1; } }
            #css_box{width:40px;height:40px;background:#3b82f6;animation:fade 40ms linear 1 forwards;}
            #wa_box{width:40px;height:40px;background:#10b981;}
        </style></head><body>
            <div id="css_box"></div>
            <div id="wa_box"></div>
            <script>
                window.__scrolls = 0;
                window.__cssEnd = 0;
                window.__waFinish = 0;
                window.addEventListener('scroll', () => {
                    window.__scrolls++;
                    const t0 = performance.now();
                    while (performance.now() - t0 < 2.6) {}
                });
                document.getElementById('css_box').addEventListener('animationend', () => {
                    window.__cssEnd++;
                });
                const anim = document.getElementById('wa_box').animate(
                    [{ opacity: 0.2 }, { opacity: 1 }],
                    { duration: 40, fill: 'forwards' }
                );
                anim.addEventListener('finish', () => {
                    window.__waFinish++;
                });
            </script>
        </body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/anim-lifecycle-busy-scroll").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 400.0, height: 300.0 };
        let mut tab = Tab::empty(89, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        tab.ensure_layout(&mut fonts);

        let read_usize = |tab: &mut Tab, expr: &str| -> usize {
            let js = tab.js.as_mut().unwrap();
            let v = js.eval_script(expr).unwrap();
            js.val_to_string(&v).parse().unwrap()
        };
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(2) {
            tab.scroll_at(vp, 100.0, 100.0, 0.0, 20.0);
            let _ = tab.tick_input(&mut storage);
            if read_usize(&mut tab, "String(window.__cssEnd)") >= 1
                && read_usize(&mut tab, "String(window.__waFinish)") >= 1
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        assert!(
            read_usize(&mut tab, "String(window.__scrolls)") >= 2,
            "busy scroll listener should have executed across multiple scroll frames"
        );
        assert_eq!(
            read_usize(&mut tab, "String(window.__cssEnd)"),
            1,
            "CSS animationend must deliver during sustained scrolling even when scroll listener exceeds 2ms"
        );
        assert_eq!(
            read_usize(&mut tab, "String(window.__waFinish)"),
            1,
            "WAAPI finish event must deliver during sustained scrolling even when scroll listener exceeds 2ms"
        );
    }

    #[test]
    fn responsive_svg_above_1024px_rerasterizes_on_viewport_resize() {
        let html = r##"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;}
            svg{display:block;width:100%;height:100px;}
        </style></head><body>
            <svg id="hero"><rect x="0" y="0" width="100" height="100" fill="#ef4444"/></svg>
        </body></html>"##;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/svg-clamped-resize").unwrap();
        let vp1 = Rect { x: 0.0, y: 0.0, width: 1200.0, height: 120.0 };
        let mut tab = Tab::empty(90, url.clone(), http, &storage, vp1.width, vp1.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut p1 = Painter::new(1200, 120);
        tab.paint(&mut p1, &mut fonts, vp1, false);
        assert_eq!(p1.pixels[50 * 1200 + 50], 0xFF_EF_44_44);
        assert_eq!(p1.pixels[50 * 1200 + 115], 0xFF_FF_FF_FF);

        // Resize viewport from 1200px -> 1600px: clamped raster width stays 1024px,
        // while SVG CSS viewport width changes so the 100px rect must stay 100px wide.
        let vp2 = Rect { x: 0.0, y: 0.0, width: 1600.0, height: 120.0 };
        tab.set_viewport(1600.0, 120.0, false);
        let mut fast_p = Painter::new(1600, 120);
        let mut ref_p = Painter::new(1600, 120);
        tab.paint(&mut fast_p, &mut fonts, vp2, false);
        tab.svg_cache.clear();
        tab.svg_cache_fingerprints.clear();
        tab.retained_scroll_bufs.clear();
        tab.paint(&mut ref_p, &mut fonts, vp2, false);
        assert_eq!(
            fast_p.pixels, ref_p.pixels,
            "clamped responsive SVG (>1024px) must key by CSS viewport dimensions and match fresh rasterization"
        );
        assert_eq!(
            fast_p.pixels[50 * 1600 + 50],
            0xFF_EF_44_44,
            "100px rect must still cover x=50 after resize to 1600px"
        );
        assert_eq!(
            fast_p.pixels[50 * 1600 + 115],
            0xFF_FF_FF_FF,
            "100px rect must NOT stretch to ~133px by reusing 1200px SVG raster"
        );
    }

    #[test]
    fn svg_fingerprint_distinguishes_omitted_and_zero_fill_and_stroke_opacity() {
        let html = r##"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;}
            #wrap rect{fill:#ef4444;stroke:#1d4ed8;stroke-width:8px;}
            #wrap.hide-fill rect{fill-opacity:0;}
            #wrap.hide-stroke rect{stroke-opacity:0;}
        </style></head><body>
            <div id="wrap"><svg id="ic" width="80" height="80" viewBox="0 0 80 80">
                <rect x="12" y="12" width="56" height="56"/>
            </svg></div>
        </body></html>"##;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/svg-zero-opacity").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 100.0, height: 100.0 };
        let mut tab = Tab::empty(91, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(100, 100);
        let mut ref_p = Painter::new(100, 100);
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let svg_id = tab.doc().unwrap().get_element_by_id("ic").unwrap();
        let fp_default = svg_subtree_fingerprint(tab.doc().unwrap(), &tab.styles, svg_id).unwrap();
        assert_eq!(fast_p.pixels[40 * 100 + 40], 0xFF_EF_44_44);
        assert_eq!(fast_p.pixels[12 * 100 + 40], 0xFF_1D_4E_D8);

        // Toggle `fill-opacity: 0` on a shape that already has `VectorStyle` (`stroke-width: 8px`).
        tab.js
            .as_mut()
            .unwrap()
            .eval_script("document.getElementById('wrap').className = 'hide-fill';")
            .unwrap();
        tab.needs_style_and_layout = true;
        tab.ensure_layout(&mut fonts);
        let fp_zero_fill = svg_subtree_fingerprint(tab.doc().unwrap(), &tab.styles, svg_id).unwrap();
        assert_ne!(
            fp_default, fp_zero_fill,
            "SVG fingerprint must distinguish omitted fill-opacity from explicit fill-opacity: 0"
        );
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        assert_eq!(
            fast_p.pixels[40 * 100 + 40],
            0xFF_FF_FF_FF,
            "fill-opacity: 0 must evict cached SVG raster and hide interior fill"
        );

        // Toggle `stroke-opacity: 0` (omitted -> 0.0) and verify cache invalidation & exact match.
        tab.js
            .as_mut()
            .unwrap()
            .eval_script("document.getElementById('wrap').className = 'hide-stroke';")
            .unwrap();
        tab.needs_style_and_layout = true;
        tab.ensure_layout(&mut fonts);
        let fp_zero_stroke = svg_subtree_fingerprint(tab.doc().unwrap(), &tab.styles, svg_id).unwrap();
        assert_ne!(
            fp_default, fp_zero_stroke,
            "SVG fingerprint must distinguish omitted stroke-opacity from explicit stroke-opacity: 0"
        );
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        tab.svg_cache.clear();
        tab.svg_cache_fingerprints.clear();
        tab.retained_scroll_bufs.clear();
        tab.paint(&mut ref_p, &mut fonts, vp, false);
        assert_eq!(fast_p.pixels, ref_p.pixels);
        assert_eq!(fast_p.pixels[40 * 100 + 40], 0xFF_EF_44_44);
        assert_eq!(
            fast_p.pixels[10 * 100 + 40],
            0xFF_FF_FF_FF,
            "stroke-opacity: 0 must evict cached SVG raster and hide outer stroke"
        );
    }

    #[test]
    fn offscreen_referenced_svg_shape_outside_defs_animates_onscreen_use_instance() {
        let html = r##"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;height:3000px;}
            @keyframes pulsefill { 0% { fill: rgb(255, 0, 0); } 100% { fill: rgb(0, 0, 255); } }
            #src_svg{position:absolute;left:0;top:2400px;width:60px;height:60px;}
            #icon{animation:pulsefill 1000ms linear infinite;}
            #dst_svg{position:absolute;left:0;top:0;width:60px;height:60px;}
        </style></head><body>
            <svg id="dst_svg" viewBox="0 0 60 60"><use href="#icon"/></svg>
            <svg id="src_svg" viewBox="0 0 60 60"><path id="icon" d="M0 0 H60 V60 H0 Z"/></svg>
        </body></html>"##;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/svg-use-outside-defs").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 120.0, height: 120.0 };
        let mut tab = Tab::empty(92, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(120, 120);
        let mut ref_p = Painter::new(120, 120);
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let px0 = fast_p.pixels[30 * 120 + 30];

        std::thread::sleep(std::time::Duration::from_millis(160));
        tab.js.as_mut().unwrap().acknowledge_animation();
        let _ = tab.tick_input(&mut storage);
        assert!(
            tab.js.as_ref().unwrap().animation_changed(),
            "animated <path id='icon'> outside <defs> inside an offscreen <svg> must NOT be culled"
        );
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let px1 = fast_p.pixels[30 * 120 + 30];
        assert_ne!(
            px0, px1,
            "onscreen <use href='#icon'> must repaint with updated animated fill ({px0:#x} -> {px1:#x})"
        );
        tab.svg_cache.clear();
        tab.svg_cache_fingerprints.clear();
        tab.retained_scroll_bufs.clear();
        tab.paint(&mut ref_p, &mut fonts, vp, false);
        assert_eq!(
            fast_p.pixels, ref_p.pixels,
            "onscreen <use> cached raster must match fresh full paint bit-for-bit"
        );
    }

    #[test]
    fn realtime_eventsource_connects_and_delivers_during_sustained_scroll_ticks() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for _ in 0..4 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /events ") {
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\ndata: ping1\n\ndata: ping2\n\n",
                    );
                    let _ = stream.flush();
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    break;
                } else {
                    let _ = stream.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    let _ = stream.flush();
                }
            }
        });

        let html = format!(
            r#"<!doctype html><html><head><style>
                html,body{{margin:0;padding:0;height:6000px;background:#fff;}}
            </style></head><body><script>
                window.__opened = 0;
                window.__msgs = [];
                const es = new EventSource('http://{addr}/events');
                es.onopen = () => {{ window.__opened++; }};
                es.onmessage = e => {{
                    window.__msgs.push(e.data);
                    if (window.__msgs.length >= 2) es.close();
                }};
            </script></body></html>"#
        );
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse(&format!("http://{addr}/")).unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 400.0, height: 300.0 };
        let mut tab = Tab::empty(93, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html, None, None, &mut storage);
        let mut fonts = FontSystem::new();
        tab.ensure_layout(&mut fonts);

        let read_str = |tab: &mut Tab, expr: &str| -> String {
            let js = tab.js.as_mut().unwrap();
            let v = js.eval_script(expr).unwrap();
            js.val_to_string(&v)
        };
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(3) {
            tab.scroll_at(vp, 100.0, 100.0, 0.0, 20.0);
            let _ = tab.tick_input(&mut storage);
            if read_str(&mut tab, "window.__msgs.join(',')") == "ping1,ping2" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        let console: Vec<String> = tab
            .js
            .as_ref()
            .unwrap()
            .console
            .iter()
            .map(|c| c.text.clone())
            .collect();
        let state = read_str(&mut tab, "String(es.readyState)");
        let msgs = read_str(&mut tab, "window.__msgs.join(',')");
        let opened = read_str(&mut tab, "String(window.__opened)");
        assert_eq!(
            opened,
            "1",
            "EventSource must open during sustained scroll ticks (readyState={state}, msgs={msgs:?}, console={console:?})"
        );
        assert_eq!(
            msgs,
            "ping1,ping2",
            "EventSource must deliver live SSE messages during sustained scroll ticks"
        );
        let _ = server.join();
    }

    #[test]
    fn indexeddb_open_and_transaction_progress_during_sustained_scroll_ticks() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;height:6000px;background:#fff;}
        </style></head><body><script>
            window.__idbResult = '';
            window.__idbErr = '';
            const req = indexedDB.open('scroll_progress_db', 1);
            req.onupgradeneeded = e => {
                e.target.result.createObjectStore('items');
            };
            req.onerror = () => { window.__idbErr = String(req.error); };
            req.onsuccess = e => {
                const db = e.target.result;
                const tx = db.transaction('items', 'readwrite');
                const store = tx.objectStore('items');
                store.put('scroll-ok', 'k1');
                const g = store.get('k1');
                g.onsuccess = () => { window.__idbResult = String(g.result); };
                tx.oncomplete = () => { db.close(); };
            };
        </script></body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/idb-scroll").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 400.0, height: 300.0 };
        let mut tab = Tab::empty(94, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        tab.ensure_layout(&mut fonts);

        let read_str = |tab: &mut Tab, expr: &str| -> String {
            let js = tab.js.as_mut().unwrap();
            let v = js.eval_script(expr).unwrap();
            js.val_to_string(&v)
        };
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(3) {
            tab.scroll_at(vp, 100.0, 100.0, 0.0, 20.0);
            let _ = tab.tick_input(&mut storage);
            if read_str(&mut tab, "window.__idbResult") == "scroll-ok" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        let err = read_str(&mut tab, "window.__idbErr");
        assert_eq!(
            read_str(&mut tab, "window.__idbResult"),
            "scroll-ok",
            "IndexedDB open/upgrade/put/get must progress during sustained scroll ticks (err={err:?})"
        );
    }

    #[test]
    fn animated_opacity_on_empty_list_item_repaints_outside_marker() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;}
            ol{margin:0;padding:20px 0 0 90px;font-size:40px;color:#000000;}
            @keyframes fade { 0% { opacity: 1; } 100% { opacity: 0.1; } }
            #item{height:50px;animation:fade 600ms linear infinite;}
        </style></head><body>
            <ol id="list"><li id="item"></li></ol>
        </body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/list-marker-opacity").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 240.0, height: 120.0 };
        let mut tab = Tab::empty(95, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(240, 120);
        let mut ref_p = Painter::new(240, 120);
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let item_id = tab.doc().unwrap().get_element_by_id("item").unwrap();
        let list_id = tab.doc().unwrap().get_element_by_id("list").unwrap();
        assert!(
            !tab.layout.as_ref().unwrap().node_is_leaf_or_clipped(item_id),
            "empty list item with outside marker must NOT be considered contained within border_box"
        );
        assert!(
            !tab.layout.as_ref().unwrap().node_is_leaf_or_clipped(list_id),
            "unclipped list ancestor containing an outside marker must NOT be considered contained"
        );
        let marker_region = |pixels: &[u32]| -> Vec<u32> {
            (0..120)
                .flat_map(|y| pixels[y * 240..y * 240 + 90].iter().copied())
                .collect()
        };
        let marker_region_before = marker_region(&fast_p.pixels);
        assert!(
            marker_region_before.iter().any(|&px| px != 0xFF_FF_FF_FF),
            "outside list marker '1.' must paint to the left of #item's border box"
        );

        std::thread::sleep(std::time::Duration::from_millis(220));
        let _ = tab.tick_input(&mut storage);
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let saved = std::mem::take(&mut tab.retained_scroll_bufs);
        tab.paint(&mut ref_p, &mut fonts, vp, false);
        tab.retained_scroll_bufs = saved;
        assert_eq!(
            fast_p.pixels, ref_p.pixels,
            "animating opacity on empty <li> must repaint outside marker pixel-identically to full paint"
        );
        let marker_region_after = marker_region(&fast_p.pixels);
        assert_ne!(
            marker_region_before, marker_region_after,
            "outside list marker pixels must fade as <li> opacity animates"
        );
    }

    #[test]
    fn hover_color_on_list_item_repaints_outside_marker() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;}
            ol{margin:0;padding:20px 0 0 90px;font-size:40px;color:#000000;}
            #item{height:50px;}
            #item:hover{color:#ff0000;}
        </style></head><body>
            <ol><li id="item"></li></ol>
        </body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/list-marker-hover").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 240.0, height: 120.0 };
        let mut tab = Tab::empty(96, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut fast_p = Painter::new(240, 120);
        let mut ref_p = Painter::new(240, 120);
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let marker_region = |pixels: &[u32]| -> Vec<u32> {
            (0..120)
                .flat_map(|y| pixels[y * 240..y * 240 + 90].iter().copied())
                .collect()
        };
        let before = marker_region(&fast_p.pixels);
        assert!(before.iter().any(|&px| px != 0xFF_FF_FF_FF));

        // Hover inside `#item`'s border box (`x >= 90, y in 20..70`).
        tab.handle_mouse_move(vp, 140.0, 45.0, Modifiers::default(), &mut fonts);
        tab.paint(&mut fast_p, &mut fonts, vp, false);
        let saved = std::mem::take(&mut tab.retained_scroll_bufs);
        tab.paint(&mut ref_p, &mut fonts, vp, false);
        tab.retained_scroll_bufs = saved;
        assert_eq!(
            fast_p.pixels, ref_p.pixels,
            "hovering <li> must repaint its outside marker pixel-identically to full paint"
        );
        let after = marker_region(&fast_p.pixels);
        assert_ne!(
            before, after,
            "outside list marker color must update on <li>:hover"
        );
    }

    #[test]
    fn tab_memory_limit_scales_adaptively_with_host_ram() {
        const GIB: u64 = 1024 * 1024 * 1024;
        assert_eq!(tab_memory_limit_for_total_ram(None), 4 * GIB);
        assert_eq!(tab_memory_limit_for_total_ram(Some(0)), 4 * GIB);
        assert_eq!(tab_memory_limit_for_total_ram(Some(4 * GIB)), 2 * GIB);
        assert_eq!(tab_memory_limit_for_total_ram(Some(8 * GIB)), 3 * GIB);
        assert_eq!(tab_memory_limit_for_total_ram(Some(16 * GIB)), 4 * GIB);
        assert_eq!(tab_memory_limit_for_total_ram(Some(32 * GIB)), 6 * GIB);
        assert_eq!(tab_memory_limit_for_total_ram(Some(64 * GIB)), 8 * GIB);
        assert_eq!(tab_memory_limit_for_total_ram(Some(128 * GIB)), 8 * GIB);
        assert!(tab_memory_limit_bytes() >= 2 * GIB);
        let budget = tab_ast_budget();
        assert!(budget >= ferrum_js::MAX_AST_BYTES);
        assert!(budget <= ferrum_js::MAX_AST_BUDGET_CAP);
        assert!(budget >= 512 * 1024 * 1024);
    }

    #[test]
    fn tab_scripts_parse_with_limit_derived_ast_budget() {
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("about:blank").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 420., 320.);
        tab.install_html_document(
            url,
            "<!doctype html><body><script>document.title = 'budget:' + (1 + 2)</script></body>".into(),
            None, None, &mut storage,
        );
        let js = tab.js.as_ref().expect("inline script creates a runtime");
        assert_eq!(js.ast_budget(), tab_ast_budget());
        assert!(
            js.ast_budget() >= 512 * 1024 * 1024,
            "tab runtime must use the memory-limit-derived AST budget"
        );
        assert_eq!(
            tab.doc().unwrap().title().as_deref(),
            Some("budget:3")
        );
    }

    #[test]
    fn hover_with_transition_and_active_transform_updates_without_full_relayout() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;}
            #card{
                width:120px;height:80px;background:#eeeeee;color:#111111;
                transform:translateX(0px);
            }
            #card:hover{
                transition:color 0.2s linear;
                transform:translateX(16px);
                color:#ff0000;
            }
        </style></head><body><div id="card">Card</div></body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/hover-transform-motion").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 300.0, height: 160.0 };
        let mut tab = Tab::empty(97, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut painter = Painter::new(300, 160);
        tab.paint(&mut painter, &mut fonts, vp, false);
        assert!(!tab.needs_style_and_layout);

        tab.handle_mouse_move(vp, 40.0, 30.0, Modifiers::default(), &mut fonts);
        tab.apply_hover_styles();
        assert!(
            !tab.needs_style_and_layout,
            "hovering active-transform + transition element must update in-place without full relayout"
        );
        let card_id = tab.doc().unwrap().get_element_by_id("card").unwrap();
        let bounds = tab.layout.as_ref().unwrap().node_bounds[&card_id];
        assert!(
            (bounds.x - 16.0).abs() < 0.5,
            "update_layers must translate hovered card bounds to x=16, got {bounds:?}"
        );
    }

    #[test]
    fn font_resolve_is_idempotent_and_preserves_web_faces_without_churn() {
        let html = "<!doctype html><html><head><style>\
            @font-face { font-family: 'TestWebFont'; src: url('https://example.test/f.woff2'); }\
            body { font-family: 'TestWebFont', sans-serif; }\
            </style></head><body><p>Hello world</p></body></html>";
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/fonts").unwrap();
        let mut tab = Tab::empty(98, url.clone(), http, &storage, 300.0, 160.0);
        tab.install_html_document(url.clone(), html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut painter = Painter::new(300, 160);
        tab.paint(&mut painter, &mut fonts, Rect { x: 0.0, y: 0.0, width: 300.0, height: 160.0 }, false);

        // Calling `FontSet::resolve` again with no changes must leave `set_web_faces` idempotent.
        let sheets: Vec<Rc<Stylesheet>> = tab.stylesheets.iter().map(|(_, s)| Rc::clone(s)).collect();
        let vp = MediaViewport { width: 300.0, height: 160.0, dark_mode: false, reduced_motion: false };
        let js = tab.js.as_mut().unwrap();
        let pending = tab.font_set.resolve(js, &tab.styles, &sheets, vp, &url);
        assert!(pending.is_empty());
        assert!(!js.fonts.set_web_faces(HashMap::new()));
    }

    #[test]
    fn a_download_burst_defers_the_remainder_to_the_next_pass() {
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("about:blank").unwrap();
        let mut tab = Tab::empty(97, url.clone(), HttpClient::new(), &storage, 420.0, 320.0);
        tab.install_html_document(url, "<!doctype html><body>".into(), None, None, &mut storage);
        let message = |generation: u64| NetWorkerMsg {
            req_id: 0,
            started_at: std::time::Instant::now(),
            generation,
            kind: NetResourceKind::Favicon,
            req_method: "GET".into(),
            req_url: "https://test.example/favicon.ico".into(),
            result: Err("offline".into()),
            decoded: None,
            favicon: None,
            font: None,
            stylesheet: None,
            parsed_script: None,
            from_preload: false,
            no_store: false,
        };
        for _ in 0..(NET_DRAIN_MAX_MESSAGES * 3) {
            tab.tx.send(message(tab.fetch_generation)).unwrap();
        }
        tab.tick(&mut storage);
        assert!(
            tab.deferred_tick_work,
            "a capped pass must defer the remainder"
        );
        let mut left = 0;
        while tab.rx.try_recv().is_ok() {
            left += 1;
        }
        assert!(
            left >= NET_DRAIN_MAX_MESSAGES * 2,
            "one pass consumes at most the cap, left {left}"
        );
        assert!(
            left < NET_DRAIN_MAX_MESSAGES * 3,
            "the pass must consume some messages, left {left}"
        );
        // Deferred work is delivered by the following passes.
        for _ in 0..4 {
            tab.tick(&mut storage);
        }
        assert!(tab.rx.try_recv().is_err(), "the remainder must be drained");
    }
    #[test]
    fn transition_layout_refreshes_animated_layers_incrementally() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;}
            #probe{width:120px;max-height:300px;overflow:hidden;background:#2563eb;
                   transition:max-height 200ms linear;}
            body.flip #probe{max-height:100px;}
            #probe div{height:400px;}
        </style></head><body><div id="probe"><div></div></div></body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/transition-layout").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 240.0, height: 360.0 };
        let mut tab = Tab::empty(83, url.clone(), http, &storage, vp.width, vp.height);
        tab.reduced_motion = false;
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut painter = Painter::new(240, 360);
        tab.paint(&mut painter, &mut fonts, vp, false);
        let probe = tab.doc().unwrap().get_element_by_id("probe").unwrap();
        assert_eq!(tab.layout.as_ref().unwrap().node_bounds[&probe].height, 300.0);

        tab.js
            .as_mut()
            .unwrap()
            .eval_script("document.body.classList.add('flip');")
            .unwrap();
        tab.needs_style_and_layout = true;
        tab.ensure_layout(&mut fonts);
        let layout_ptr = Rc::as_ptr(tab.layout.as_ref().unwrap());
        let count = tab
            .js
            .as_mut()
            .unwrap()
            .eval_script("document.getAnimations().length")
            .unwrap();
        assert_eq!(count.to_number(), 1.0, "max-height transition must be active");

        std::thread::sleep(std::time::Duration::from_millis(70));
        let _ = tab.js.as_mut().unwrap().tick_timers_and_raf();
        tab.ensure_layout(&mut fonts);
        let height = tab.layout.as_ref().unwrap().node_bounds[&probe].height;
        assert!(
            height < 300.0 && height > 100.0,
            "transition must produce an intermediate max-height, got {height}"
        );
        assert_eq!(
            Rc::as_ptr(tab.layout.as_ref().unwrap()),
            layout_ptr,
            "layout transition layers must update the tree incrementally"
        );
        tab.paint(&mut painter, &mut fonts, vp, false);
    }

    #[test]
    fn transition_layout_on_float_and_inline_relative_page_reuses_tree() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;}
            #fl{float:left;width:40px;height:120px;background:#ccf;}
            #rel{position:relative;display:inline;top:2px;left:3px;}
            #probe{width:120px;max-height:300px;overflow:hidden;background:#2563eb;
                   transition:max-height 200ms linear;}
            body.flip #probe{max-height:100px;}
            #probe div{height:400px;}
            #tail{clear:both;height:20px;background:#eee;}
        </style></head><body><div id="fl"></div>
            <p id="para">text <span id="rel">mid</span> end</p>
            <div id="probe"><div></div></div><div id="tail"></div></body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/transition-float-rel").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 240.0, height: 360.0 };
        let mut tab = Tab::empty(84, url.clone(), http, &storage, vp.width, vp.height);
        tab.reduced_motion = false;
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut painter = Painter::new(240, 360);
        tab.paint(&mut painter, &mut fonts, vp, false);
        let probe = tab.doc().unwrap().get_element_by_id("probe").unwrap();
        let fl = tab.doc().unwrap().get_element_by_id("fl").unwrap();
        assert_eq!(tab.layout.as_ref().unwrap().node_bounds[&probe].height, 300.0);
        assert_eq!(tab.layout.as_ref().unwrap().node_bounds[&fl].width, 40.0);
        assert_eq!(tab.layout.as_ref().unwrap().node_bounds[&fl].height, 120.0);

        tab.js
            .as_mut()
            .unwrap()
            .eval_script("document.body.classList.add('flip');")
            .unwrap();
        tab.needs_style_and_layout = true;
        tab.ensure_layout(&mut fonts);
        let layout_ptr = Rc::as_ptr(tab.layout.as_ref().unwrap());
        let layout_passes = tab.telemetry.layout_passes;

        std::thread::sleep(std::time::Duration::from_millis(70));
        let _ = tab.js.as_mut().unwrap().tick_timers_and_raf();
        tab.ensure_layout(&mut fonts);
        let height = tab.layout.as_ref().unwrap().node_bounds[&probe].height;
        assert!(
            height < 300.0 && height > 100.0,
            "transition must produce an intermediate max-height, got {height}"
        );
        assert_eq!(
            Rc::as_ptr(tab.layout.as_ref().unwrap()),
            layout_ptr,
            "geometry transition must update the tree incrementally even with float/inline-relative present"
        );
        assert!(
            tab.telemetry.layout_passes > layout_passes,
            "geometry transition must be attributed as a layout pass"
        );
        assert_eq!(tab.layout.as_ref().unwrap().node_bounds[&fl].width, 40.0);
        assert_eq!(tab.layout.as_ref().unwrap().node_bounds[&fl].height, 120.0);
        tab.paint(&mut painter, &mut fonts, vp, false);
    }

    #[test]
    fn container_query_layout_updates_incrementally_and_paint_only_skips_layout() {
        let html = r#"<!doctype html><html><head><style>
            html,body{margin:0;padding:0;background:#ffffff;}
            #c{container-type:inline-size;width:200px;height:60px;background:#eee;}
            #child{width:50px;height:20px;background:#123456;}
            @container (min-width:300px){#child{width:150px;height:30px;}}
            #child.hot{color:#c00;background:#fee;}
            #tail{height:14px;background:#ddd;}
        </style></head><body><div id="c"><div id="child">x</div></div><div id="tail">tail</div></body></html>"#;
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/container-incremental").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 420.0, height: 320.0 };
        let mut tab = Tab::empty(85, url.clone(), http, &storage, vp.width, vp.height);
        tab.reduced_motion = false;
        tab.install_html_document(url, html.to_string(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut painter = Painter::new(420, 320);
        let _ = tab.tick(&mut storage);
        tab.ensure_layout(&mut fonts);
        tab.paint(&mut painter, &mut fonts, vp, false);
        let child = tab.doc().unwrap().get_element_by_id("child").unwrap();
        assert_eq!(tab.layout.as_ref().unwrap().node_bounds[&child].width, 50.0);
        assert_eq!(tab.layout.as_ref().unwrap().node_bounds[&child].height, 20.0);
        let layout_ptr = Rc::as_ptr(tab.layout.as_ref().unwrap());
        let passes_before = tab.telemetry.layout_passes;

        // Paint-only class toggle on a @container page: zero layout passes.
        tab.js
            .as_mut()
            .unwrap()
            .eval_script("document.getElementById('child').classList.add('hot');")
            .unwrap();
        tab.needs_style_and_layout = true;
        tab.ensure_layout(&mut fonts);
        assert_eq!(
            tab.telemetry.layout_passes, passes_before,
            "paint-only change on a @container page must not run layout"
        );
        assert_eq!(
            Rc::as_ptr(tab.layout.as_ref().unwrap()),
            layout_ptr,
            "paint-only container update must keep the retained tree"
        );
        assert_eq!(tab.styles[&child].color, ferrum_css::CssColor::rgb(204, 0, 0));
        assert_eq!(tab.telemetry.layout_us, 0);

        // Resizing the container feeds sizes back into the cascade and relayouts
        // incrementally (same Rc tree, updated descendant geometry).
        tab.js
            .as_mut()
            .unwrap()
            .eval_script("document.getElementById('c').style.width='400px';")
            .unwrap();
        tab.needs_style_and_layout = true;
        tab.ensure_layout(&mut fonts);
        assert!(
            tab.telemetry.layout_passes > passes_before,
            "container resize must run a layout pass"
        );
        assert_eq!(
            Rc::as_ptr(tab.layout.as_ref().unwrap()),
            layout_ptr,
            "container query feedback must update the retained tree in place"
        );
        assert_eq!(tab.layout.as_ref().unwrap().node_bounds[&child].width, 150.0);
        assert_eq!(tab.layout.as_ref().unwrap().node_bounds[&child].height, 30.0);
        tab.paint(&mut painter, &mut fonts, vp, false);
    }

    #[test]
    fn paint_only_class_toggle_skips_layout_and_preserves_geometry() {
        let mut html = String::from(
            "<!doctype html><html><head><style>\
             :root { --ink: #111; --bg: #fff; }\
             body { color: var(--ink); background: var(--bg); }\
             body.flip { --ink: #eee; --bg: #111; }\
             .item { padding: 1px 0; color: var(--ink); background: var(--bg); }\
             .item.hot { width: 120px; }\
             .item .name { font-weight: 600; }\
             .item .link { color: #0055aa; }\
             </style></head><body><div id='probe'>",
        );
        for i in 0..140 {
            html.push_str(&format!(
                "<div class='item' id='i{i}'><span class='name'>n{i}</span><a class='link' href='#l{i}'>l{i}</a></div>"
            ));
        }
        html.push_str("</div></body></html>");
        let mut storage = BrowserStorage::in_memory();
        let http = HttpClient::new();
        let url = Url::parse("https://example.test/paint-only-body").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 420.0, height: 320.0 };
        let mut tab = Tab::empty(71, url.clone(), http, &storage, vp.width, vp.height);
        tab.install_html_document(url, html, None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut painter = Painter::new(420, 320);
        let _ = tab.tick(&mut storage);
        tab.ensure_layout(&mut fonts);
        tab.paint(&mut painter, &mut fonts, vp, false);

        let layout_before = Rc::as_ptr(tab.layout.as_ref().unwrap()) as usize;
        let bounds_before = tab.layout.as_ref().unwrap().node_bounds.clone();
        let passes_before = tab.telemetry.layout_passes;
        let body = tab.doc().unwrap().body().unwrap();
        assert_eq!(tab.styles[&body].color, ferrum_css::CssColor::rgb(0x11, 0x11, 0x11));
        let probe = tab.doc().unwrap().get_element_by_id("probe").unwrap();
        let probe_height = bounds_before[&probe].height;

        tab.js
            .as_mut()
            .unwrap()
            .eval_script("document.body.classList.toggle('flip')")
            .unwrap();
        let _ = tab.tick(&mut storage);
        assert!(tab.needs_style_and_layout, "class toggle must schedule style");
        tab.ensure_layout(&mut fonts);
        assert_eq!(
            tab.telemetry.layout_passes, passes_before,
            "paint-only body class toggle must not run layout"
        );
        assert_eq!(
            Rc::as_ptr(tab.layout.as_ref().unwrap()) as usize,
            layout_before,
            "paint-only toggle must patch the retained tree in place"
        );
        assert_eq!(tab.telemetry.layout_us, 0, "paint-only toggle must not bill layout time");
        assert_eq!(tab.styles[&body].color, ferrum_css::CssColor::rgb(0xee, 0xee, 0xee));
        assert_eq!(tab.styles[&body].background_color, ferrum_css::CssColor::rgb(0x11, 0x11, 0x11));
        assert_eq!(
            tab.layout.as_ref().unwrap().node_bounds, bounds_before,
            "paint-only update must not move boxes"
        );
        let js = tab.js.as_mut().unwrap();
        assert_eq!(
            js.view.styles.get(&body).unwrap().color,
            ferrum_css::CssColor::rgb(0xee, 0xee, 0xee)
        );
        let height = js
            .eval_script("document.getElementById('probe').offsetHeight")
            .unwrap();
        assert_eq!(height.to_number(), f64::from(probe_height.round()));
        let computed = js.eval_script("getComputedStyle(document.body).color").unwrap();
        assert_eq!(js.val_to_string(&computed), "rgb(238, 238, 238)");

        // A layout-affecting class toggle still runs layout and moves boxes.
        tab.js
            .as_mut()
            .unwrap()
            .eval_script("document.getElementById('i0').classList.toggle('hot')")
            .unwrap();
        let _ = tab.tick(&mut storage);
        assert!(tab.needs_style_and_layout);
        tab.ensure_layout(&mut fonts);
        assert!(
            tab.telemetry.layout_passes > passes_before,
            "width change must run layout"
        );
        let i0 = tab.doc().unwrap().get_element_by_id("i0").unwrap();
        assert_eq!(tab.layout.as_ref().unwrap().node_bounds[&i0].width, 120.0);
    }

    #[test]
    fn partial_paint_damage_rect_matches_full_paint_and_preserves_untouched_pixels() {
        let mut html = String::from(
            "<!doctype html><html><body style='margin:0;background:#eef2f7;font:14px/16px sans-serif'>",
        );
        for i in 0..120 {
            let bg = if i % 2 == 0 { "#ffffff" } else { "#dbeafe" };
            html.push_str(&format!(
                "<div style='height:16px;background:{bg};color:#0f172a'>row {i} paint-damage</div>"
            ));
        }
        html.push_str("</body></html>");
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("https://example.test/partial-damage").unwrap();
        let vp = Rect { x: 0.0, y: 0.0, width: 240.0, height: 200.0 };
        let mut tab = Tab::empty(72, url.clone(), HttpClient::new(), &storage, vp.width, vp.height);
        tab.install_html_document(url, html, None, None, &mut storage);
        let mut fonts = FontSystem::new();
        let mut full = Painter::new(240, 200);
        tab.paint(&mut full, &mut fonts, vp, false);
        let expected = full.pixels.clone();

        let damage = Rect { x: 20.0, y: 40.0, width: 120.0, height: 50.0 };
        let sentinel = 0xFF01_0203u32;
        let mut partial = Painter::new(240, 200);
        partial.pixels.fill(sentinel);
        let did_partial = tab.paint_ex(&mut partial, &mut fonts, vp, false, Some(damage));
        assert!(did_partial, "paint_ex must take the partial damage path");
        for y in 0..200u32 {
            for x in 0..240u32 {
                let px = partial.pixels[(y * 240 + x) as usize];
                let inside = (x as f32) >= damage.x
                    && (x as f32) < damage.right()
                    && (y as f32) >= damage.y
                    && (y as f32) < damage.bottom();
                if inside {
                    assert_eq!(
                        px,
                        expected[(y * 240 + x) as usize],
                        "partial paint mismatch at ({x},{y})"
                    );
                } else {
                    assert_eq!(px, sentinel, "partial paint touched pixel outside damage ({x},{y})");
                }
            }
        }
        assert!(tab.last_paint_damage.incremental, "partial damage must be reported as incremental");
        assert!(tab.last_paint_damage.scroll_shift.is_none());
        assert_eq!(tab.last_paint_damage.dirty_spans, vec![(40, 90)]);
    }

    #[test]
    fn damage_rect_merge_keeps_l_shapes_and_row_spans_are_bounded() {
        let top = Rect { x: 0.0, y: 0.0, width: 300.0, height: 30.0 };
        let side = Rect { x: 0.0, y: 28.0, width: 30.0, height: 202.0 };
        let merged = merge_dirty_rects(vec![top, side]);
        assert_eq!(merged.len(), 2, "navbar + sidebar must not inflate into a viewport box");
        let rows: Vec<Rect> = (0..6)
            .map(|i| Rect { x: 0.0, y: 10.0 + i as f32 * 20.0, width: 20.0, height: 4.0 })
            .collect();
        let spans = rects_to_viewport_row_spans(&rows, 0, 200);
        assert!(spans.len() <= 4);
        for r in &rows {
            let row = r.y as u32;
            assert!(spans.iter().any(|&(a, b)| a <= row && row < b), "row {row} dropped");
        }
    }

    #[test]
    fn blank_top_level_and_host_managed_documents_follow_doctype_for_compat_mode() {
        let mut storage = BrowserStorage::in_memory();
        let blank_url = Url::parse("about:blank").unwrap();

        // Top-level / host-managed `about:blank` without a DOCTYPE is quirks.
        let mut blank_tab = Tab::empty(
            1,
            blank_url.clone(),
            HttpClient::new(),
            &storage,
            420.0,
            320.0,
        );
        blank_tab.install_html_document(
            blank_url.clone(),
            String::from("<html><body></body></html>"),
            None,
            None,
            &mut storage,
        );
        let blank_mode = {
            let js = blank_tab.js.as_mut().unwrap();
            let v = js.eval_script("document.compatMode").unwrap();
            js.val_to_string(&v)
        };
        assert_eq!(blank_mode, "BackCompat");

        // With a DOCTYPE it resolves to standards.
        let mut doctype_tab = Tab::empty(
            2,
            blank_url.clone(),
            HttpClient::new(),
            &storage,
            420.0,
            320.0,
        );
        doctype_tab.install_html_document(
            blank_url.clone(),
            String::from("<!doctype html><html><body></body></html>"),
            None,
            None,
            &mut storage,
        );
        let doctype_mode = {
            let js = doctype_tab.js.as_mut().unwrap();
            let v = js.eval_script("document.compatMode").unwrap();
            js.val_to_string(&v)
        };
        assert_eq!(doctype_mode, "CSS1Compat");

        // Host-managed `about:srcdoc` is fixed to no-quirks even without a
        // DOCTYPE and survives document.open()/write()/close().
        let mut srcdoc_tab = Tab::empty(
            3,
            blank_url.clone(),
            HttpClient::new(),
            &storage,
            420.0,
            320.0,
        );
        srcdoc_tab.install_srcdoc_document(
            blank_url.clone(),
            String::from("<p>no doctype</p>"),
            None,
            None,
            &mut storage,
        );
        let srcdoc_mode = {
            let js = srcdoc_tab.js.as_mut().unwrap();
            let v = js.eval_script("document.compatMode").unwrap();
            js.val_to_string(&v)
        };
        assert_eq!(srcdoc_mode, "CSS1Compat");
        let srcdoc_after_open = {
            let js = srcdoc_tab.js.as_mut().unwrap();
            let v = js
                .eval_script(
                    "document.open(); document.write('<p>x</p>'); document.close(); document.compatMode",
                )
                .unwrap();
            js.val_to_string(&v)
        };
        assert_eq!(srcdoc_after_open, "CSS1Compat");

        // A top-level about:blank resets to no-quirks on document.open(), and
        // close() decides mode from the written DOCTYPE.
        let mut open_blank = Tab::empty(
            4,
            blank_url.clone(),
            HttpClient::new(),
            &storage,
            420.0,
            320.0,
        );
        open_blank.install_html_document(
            blank_url.clone(),
            String::from("<html><body></body></html>"),
            None,
            None,
            &mut storage,
        );
        let open_mode = {
            let js = open_blank.js.as_mut().unwrap();
            let v = js.eval_script("document.open(); document.compatMode").unwrap();
            js.val_to_string(&v)
        };
        assert_eq!(open_mode, "CSS1Compat");
        let closed_no_doctype = {
            let js = open_blank.js.as_mut().unwrap();
            let v = js
                .eval_script("document.write('<p>y</p>'); document.close(); document.compatMode")
                .unwrap();
            js.val_to_string(&v)
        };
        assert_eq!(closed_no_doctype, "BackCompat");
        let closed_doctype = {
            let js = open_blank.js.as_mut().unwrap();
            let v = js
                .eval_script(
                    "document.open(); document.write('<!doctype html><p>z</p>'); document.close(); document.compatMode",
                )
                .unwrap();
            js.val_to_string(&v)
        };
        assert_eq!(closed_doctype, "CSS1Compat");
    }

    #[test]
    fn media_scan_keys_follow_theme_motion_epoch_picture_and_preload() {
        const LIGHT: &str =
            "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==";
        const DARK: &str =
            "data:image/gif;base64,R0lGODlhAQABAIAAAP///wAAACH5BAEAAAAALAAAAAABAAEAAAICRAEAOw==";
        const CALM: &str =
            "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("https://scan.example/page").unwrap();
        let html = format!(
            r#"<!doctype html><body style="margin:0">
                <picture>
                    <source media="(prefers-color-scheme: dark)" srcset="{DARK}">
                    <source media="(prefers-reduced-motion: reduce)" srcset="{CALM}">
                    <img id="p" src="{LIGHT}">
                </picture>
                <link id="pre" rel="preload" as="style" media="(prefers-color-scheme: dark)" href="data:text/css,body%7Bcolor%3Ared%7D">
                <link id="prem" rel="preload" as="style" media="(prefers-reduced-motion: reduce)" href="data:text/css,body%7Bcolor%3Ablue%7D">
            </body>"#
        );
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 420., 320.);
        tab.dark_mode = false;
        tab.reduced_motion = false;
        tab.install_html_document(url, html, None, None, &mut storage);
        tab.js.as_mut().unwrap().initialize_reduced_motion(false);
        tab.scan_eager_images();
        let img = tab.doc().unwrap().get_element_by_id("p").unwrap();
        let pre = tab.doc().unwrap().get_element_by_id("pre").unwrap();
        let prem = tab.doc().unwrap().get_element_by_id("prem").unwrap();
        let selected = |tab: &Tab| {
            tab.js
                .as_ref()
                .and_then(|js| js.doc.image_sources.get(&img))
                .map(|s| s.key().to_owned())
        };
        assert_eq!(selected(&tab).as_deref(), Some(LIGHT));
        let light_key = tab.last_eager_image_scan.expect("scan key recorded");
        // Repeat scan with unchanged inputs must keep the same key (early return).
        tab.scan_eager_images();
        assert_eq!(tab.last_eager_image_scan, Some(light_key));
        // Light theme: the dark-media preload link does not match yet.
        tab.scan_dynamic_links();
        assert!(!tab.preload_links.contains_key(&pre));
        // `link_media_matches` feeds the same theme/motion viewport as the scan.
        // Probe it with a detached element as well.
        let probe = tab
            .js
            .as_mut()
            .unwrap()
            .doc
            .create_element(
                "link",
                ferrum_html::Namespace::Html,
                vec![(
                    "media".to_string(),
                    "(prefers-color-scheme: dark)".to_string(),
                )],
            );
        let probe_el = tab.doc().unwrap().as_element(probe).unwrap().clone();
        assert!(!tab.link_media_matches(&probe_el));
        let probe_motion = tab
            .js
            .as_mut()
            .unwrap()
            .doc
            .create_element(
                "link",
                ferrum_html::Namespace::Html,
                vec![(
                    "media".to_string(),
                    "(prefers-reduced-motion: reduce)".to_string(),
                )],
            );
        let probe_motion_el = tab.doc().unwrap().as_element(probe_motion).unwrap().clone();
        assert!(!tab.link_media_matches(&probe_motion_el));

        // In-process theme toggle invalidates both scan caches via set_dark_mode.
        tab.change_theme(true);
        assert!(tab.last_eager_image_scan.is_none());
        assert!(tab.last_link_scan.is_none());
        assert!(
            tab.link_media_matches(&probe_el),
            "theme switch must reach <link media> matching"
        );
        tab.scan_eager_images();
        tab.scan_dynamic_links();
        assert_eq!(selected(&tab).as_deref(), Some(DARK));
        assert_ne!(tab.last_eager_image_scan, Some(light_key));
        assert!(
            tab.preload_links.contains_key(&pre),
            "dark preload link must match after theme switch"
        );

        // Motion preference switch selects the reduced-motion <source>.
        tab.change_theme(false);
        tab.scan_eager_images();
        assert_eq!(selected(&tab).as_deref(), Some(LIGHT));
        tab.set_reduced_motion(true);
        assert!(tab.last_eager_image_scan.is_none());
        assert!(tab.last_link_scan.is_none());
        tab.scan_eager_images();
        assert_eq!(selected(&tab).as_deref(), Some(CALM));
        assert!(
            tab.link_media_matches(&probe_motion_el),
            "reduced-motion switch must reach <link media> matching"
        );
        tab.scan_dynamic_links();
        assert!(
            tab.preload_links.contains_key(&prem),
            "reduced-motion preload link must match after motion switch"
        );

        // OS-level reduced-motion updates `js.reduced_motion` directly; the key
        // must still notice without any explicit cache reset.
        tab.set_reduced_motion(false);
        tab.scan_eager_images();
        tab.scan_dynamic_links();
        assert_eq!(selected(&tab).as_deref(), Some(LIGHT));
        let before_os = tab.last_eager_image_scan;
        let before_os_link = tab.last_link_scan;
        tab.js.as_mut().unwrap().reduced_motion = true;
        tab.scan_eager_images();
        tab.scan_dynamic_links();
        assert_ne!(tab.last_eager_image_scan, before_os);
        assert_ne!(tab.last_link_scan, before_os_link);
        assert_eq!(selected(&tab).as_deref(), Some(CALM));

        // Navigation/document epoch replacement invalidates via the key.
        let before_epoch = tab.last_eager_image_scan;
        let before_epoch_link = tab.last_link_scan;
        tab.js.as_mut().unwrap().doc.reepoch();
        tab.scan_eager_images();
        tab.scan_dynamic_links();
        assert_ne!(tab.last_eager_image_scan, before_epoch);
        assert_ne!(tab.last_link_scan, before_epoch_link);

        // Viewport/zoom resets keep both caches explicitly invalidated too.
        tab.set_viewport(500., 360., false);
        assert!(tab.last_eager_image_scan.is_none());
        assert!(tab.last_link_scan.is_none());
        tab.set_zoom(1.5);
        assert!(tab.last_eager_image_scan.is_none());
        assert!(tab.last_link_scan.is_none());
    }

    #[test]
    fn media_scan_keys_follow_theme_and_motion_in_child_frame() {
        const LIGHT: &str =
            "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==";
        const DARK: &str =
            "data:image/gif;base64,R0lGODlhAQABAIAAAP///wAAACH5BAEAAAAALAAAAAABAAEAAAICRAEAOw==";
        const CALM: &str =
            "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("https://frame-scan.example/parent").unwrap();
        let child_html = format!(
            r#"<!doctype html><body style='margin:0'><picture><source media='(prefers-color-scheme: dark)' srcset='{DARK}'><source media='(prefers-reduced-motion: reduce)' srcset='{CALM}'><img id='cp' src='{LIGHT}'></picture><link id='cpre' rel='preload' as='style' media='(prefers-color-scheme: dark)' href='data:text/css,body%7Bcolor%3Ared%7D'></body>"#
        );
        let html = format!(
            r#"<!doctype html><body style="margin:0"><iframe id="f" srcdoc="{child_html}"></iframe></body>"#
        );
        let mut tab = Tab::empty(2, url.clone(), HttpClient::new(), &storage, 420., 320.);
        tab.dark_mode = false;
        tab.reduced_motion = false;
        tab.install_html_document(url, html, None, None, &mut storage);
        for _ in 0..10 {
            if tab
                .frames
                .child_tabs()
                .any(|c| c.doc().and_then(|d| d.get_element_by_id("cp")).is_some())
            {
                break;
            }
            tab.tick(&mut storage);
        }
        let selected = |tab: &Tab, img: NodeId| {
            tab.js
                .as_ref()
                .and_then(|js| js.doc.image_sources.get(&img))
                .map(|s| s.key().to_owned())
        };
        let child_img = {
            let child = tab
                .frames
                .child_tabs_mut()
                .find(|c| c.doc().and_then(|d| d.get_element_by_id("cp")).is_some())
                .expect("child iframe with picture");
            child.dark_mode = false;
            child.reduced_motion = false;
            child.js.as_mut().unwrap().initialize_reduced_motion(false);
            let img = child.doc().unwrap().get_element_by_id("cp").unwrap();
            let pre = child.doc().unwrap().get_element_by_id("cpre").unwrap();
            child.scan_eager_images();
            child.scan_dynamic_links();
            assert_eq!(selected(child, img).as_deref(), Some(LIGHT));
            assert!(!child.preload_links.contains_key(&pre));
            assert!(child.last_eager_image_scan.is_some());
            assert!(child.last_link_scan.is_some());
            img
        };

        // In-process theme change propagates to the child frame and its scan
        // caches are invalidated there as well.
        tab.change_theme(true);
        {
            let child = tab
                .frames
                .child_tabs_mut()
                .find(|c| c.doc().and_then(|d| d.get_element_by_id("cp")).is_some())
                .expect("child tab");
            assert!(child.dark_mode);
            assert!(child.js.as_ref().unwrap().dark_mode);
            assert!(child.last_eager_image_scan.is_none());
            assert!(child.last_link_scan.is_none());
            child.scan_eager_images();
            child.scan_dynamic_links();
            let pre = child.doc().unwrap().get_element_by_id("cpre").unwrap();
            assert_eq!(selected(child, child_img).as_deref(), Some(DARK));
            assert!(child.preload_links.contains_key(&pre));
        }

        tab.change_theme(false);
        {
            let child = tab
                .frames
                .child_tabs_mut()
                .find(|c| c.doc().and_then(|d| d.get_element_by_id("cp")).is_some())
                .expect("child tab");
            assert!(!child.dark_mode);
            assert!(child.last_eager_image_scan.is_none());
            child.scan_eager_images();
            assert_eq!(selected(child, child_img).as_deref(), Some(LIGHT));
        }

        // Motion preference changes propagate as well and select the
        // reduced-motion picture source in the child.
        tab.set_reduced_motion(true);
        {
            let child = tab
                .frames
                .child_tabs_mut()
                .find(|c| c.doc().and_then(|d| d.get_element_by_id("cp")).is_some())
                .expect("child tab");
            assert!(child.reduced_motion);
            assert!(child.js.as_ref().unwrap().reduced_motion);
            assert!(child.last_eager_image_scan.is_none());
            assert!(child.last_link_scan.is_none());
            child.scan_eager_images();
            assert_eq!(selected(child, child_img).as_deref(), Some(CALM));
        }
    }
}


#[cfg(test)]
mod resource_cache_tab_tests {
    use super::*;

    #[test]
    fn stylesheet_cache_normalises_imports_and_fonts_against_final_url() {
        let _guard = crate::resource_cache::test_lock();
        let body = b"@import \"base.css\"; @font-face{font-family:X;src:url(font.woff2)} body{color:red}";
        let resp = HttpResponse {
            final_url: Url::parse("https://cdn.example.test/css/site.css").unwrap(),
            version: None,
            status: 200,
            reason: String::from("OK"),
            headers: Vec::new(),
            body: body.to_vec(),
            encoded_body_size: body.len(),
            duration_ms: 0,
            timing: Default::default(),
            from_cache: false,
            origin_tainted: false,
            tls_info: None,
            csp: None,
            nosniff: false,
        };
        let scope = crate::resource_cache::ephemeral_scope();
        let generation = crate::resource_cache::scope_generation(scope);
        let sheet = parse_stylesheet_for_response(&resp, scope, generation, true);
        assert_eq!(
            sheet.imports,
            vec![String::from("https://cdn.example.test/css/base.css")]
        );
        assert_eq!(
            sheet.import_rules[0].url,
            "https://cdn.example.test/css/base.css"
        );
        assert_eq!(
            sheet.font_faces[0].sources,
            vec![String::from("https://cdn.example.test/css/font.woff2")]
        );
        assert!(crate::resource_cache::stats_for_scope(scope).entries >= 1);
        let again = parse_stylesheet_for_response(&resp, scope, generation, true);
        assert_eq!(again.import_rules[0].url, sheet.import_rules[0].url);
        assert_eq!(crate::resource_cache::stats_for_scope(scope).style_hits, 1);
        crate::resource_cache::clear_scope(scope);
    }

    #[test]
    fn sandboxed_opaque_tab_uses_ephemeral_resource_cache_scope() {
        let _guard = crate::resource_cache::test_lock();
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("about:blank").unwrap();
        let popup = TabPopupInit {
            sandbox: Some(ferrum_js::PopupSandbox::from_attr("")),
            ..Default::default()
        };
        let tab = Tab::new_with_request(
            1,
            HttpRequest::get(url),
            HttpClient::new(),
            &mut storage,
            300.,
            200.,
            popup,
            None,
        );
        assert_ne!(tab.cache_scope(), storage.resource_cache_scope());
        assert_eq!(tab.cache_scope() >> 63, 1);
        crate::resource_cache::clear_scope(tab.cache_scope());
    }

    #[test]
    fn tabs_of_one_profile_share_a_scope_but_isolated_profiles_do_not() {
        let _guard = crate::resource_cache::test_lock();
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("about:blank").unwrap();
        let first = Tab::new(
            1,
            url.clone(),
            HttpClient::new(),
            &mut storage,
            300.,
            200.,
        );
        let second = Tab::new(
            2,
            url.clone(),
            HttpClient::new(),
            &mut storage,
            300.,
            200.,
        );
        assert_eq!(first.cache_scope(), second.cache_scope());
        assert_eq!(first.cache_scope(), storage.resource_cache_scope());
        let mut other_storage = BrowserStorage::in_memory();
        let other = Tab::new(
            1,
            url,
            HttpClient::new(),
            &mut other_storage,
            300.,
            200.,
        );
        assert_ne!(first.cache_scope(), other.cache_scope());
        crate::resource_cache::clear_scope(first.cache_scope());
        crate::resource_cache::clear_scope(other.cache_scope());
    }

    #[test]
    fn authorization_and_request_no_store_block_processed_caching() {
        let url = Url::parse("https://example.test/app.js").unwrap();
        let plain = HttpRequest::get(url.clone());
        assert!(!request_blocks_processed_cache(&plain));
        let mut authorized = HttpRequest::get(url.clone());
        authorized
            .headers
            .push((String::from("Authorization"), String::from("Bearer secret")));
        assert!(request_blocks_processed_cache(&authorized));
        let mut proxy_authorized = HttpRequest::get(url.clone());
        proxy_authorized.headers.push((
            String::from("proxy-authorization"),
            String::from("Basic x"),
        ));
        assert!(request_blocks_processed_cache(&proxy_authorized));
        let mut no_store = HttpRequest::get(url);
        no_store.cache_mode = ferrum_net::CacheMode::NoStore;
        assert!(request_blocks_processed_cache(&no_store));
    }

    #[test]
    fn no_store_stylesheet_is_not_looked_up_or_stored() {
        let _guard = crate::resource_cache::test_lock();
        let body = b"@import \"base.css\"; body{color:red}";
        let resp = HttpResponse {
            final_url: Url::parse("https://cdn.example.test/css/site.css").unwrap(),
            version: None,
            status: 200,
            reason: String::from("OK"),
            headers: Vec::new(),
            body: body.to_vec(),
            encoded_body_size: body.len(),
            duration_ms: 0,
            timing: Default::default(),
            from_cache: false,
            origin_tainted: false,
            tls_info: None,
            csp: None,
            nosniff: false,
        };
        let scope = crate::resource_cache::ephemeral_scope();
        let generation = crate::resource_cache::scope_generation(scope);
        let first = parse_stylesheet_for_response(&resp, scope, generation, false);
        let second = parse_stylesheet_for_response(&resp, scope, generation, false);
        assert_eq!(first.imports, second.imports);
        let stats = crate::resource_cache::stats_for_scope(scope);
        assert_eq!(stats.entries, 0, "no-store stylesheet must not be cached");
        assert_eq!(stats.style_hits, 0);
        assert_eq!(stats.style_misses, 0, "no-store skips the lookup too");
        crate::resource_cache::clear_scope(scope);
    }

    #[test]
    fn document_response_policy_controls_inline_script_caching() {
        let report = |url: &str, status: u16, headers: Vec<(&str, &str)>| {
            let mut resp = HttpResponse {
                final_url: Url::parse(url).unwrap(),
                version: None,
                status,
                reason: String::from("OK"),
                headers: Vec::new(),
                body: b"<!doctype html><script>var x = 1;</script>".to_vec(),
                encoded_body_size: 0,
                duration_ms: 0,
                timing: Default::default(),
                from_cache: false,
                origin_tainted: false,
                tls_info: None,
                csp: None,
                nosniff: false,
            };
            for (name, value) in headers {
                resp.headers.push((String::from(name), String::from(value)));
            }
            resp
        };
        let ok = report("https://doc.example.test/", 200, vec![]);
        assert!(crate::resource_cache::document_allows_processed_cache(&ok));
        let with_cookie = report(
            "https://doc.example.test/",
            200,
            vec![("Set-Cookie", "a=b")],
        );
        assert!(
            crate::resource_cache::document_allows_processed_cache(&with_cookie),
            "a cookie alone does not forbid caching inline script text of the document"
        );
        let no_store = report(
            "https://doc.example.test/",
            200,
            vec![("Cache-Control", "no-store")],
        );
        assert!(!crate::resource_cache::document_allows_processed_cache(&no_store));
        let private = report(
            "https://doc.example.test/",
            200,
            vec![("Cache-Control", "private, max-age=60")],
        );
        assert!(!crate::resource_cache::document_allows_processed_cache(&private));
        for status in [204u16, 205, 206, 304, 404] {
            let resp = report("https://doc.example.test/", status, vec![]);
            assert!(
                !crate::resource_cache::document_allows_processed_cache(&resp),
                "status {status} must not permit processed caching"
            );
        }
    }

    #[test]
    fn inline_script_cache_respects_document_eligibility() {
        let _guard = crate::resource_cache::test_lock();
        let scope = crate::resource_cache::ephemeral_scope();
        let doc = "https://inline.example.test/page.html";
        let big = "var inlineLong = 1;\n".repeat(300);
        assert!(big.len() >= 4096);
        let generation = crate::resource_cache::scope_generation(scope);
        let digest = crate::resource_cache::content_digest(big.as_bytes());
        let variant = crate::resource_cache::variant_tag(&digest, big.len());
        for ordinal in 0..2u32 {
            let _ = crate::resource_cache::parse_inline_script(
                scope,
                generation,
                doc,
                ordinal,
                false,
                &big,
                ferrum_js::MAX_AST_BYTES,
            )
            .unwrap();
        }
        let stats = crate::resource_cache::stats_for_scope(scope);
        assert_eq!(stats.entries, 0);
        assert_eq!(stats.script_hits, 0);
        assert_eq!(stats.script_misses, 0);
        let key = format!("{doc}#inline-0");
        assert!(
            crate::resource_cache::lookup_inline_script(scope, &key, variant, &digest, big.len())
                .is_none(),
            "a no-store/private document must not seed the shared cache"
        );

        let _ = crate::resource_cache::parse_inline_script(
            scope,
            generation,
            doc,
            0,
            true,
            &big,
            ferrum_js::MAX_AST_BYTES,
        )
        .unwrap();
        assert!(
            crate::resource_cache::lookup_inline_script(scope, &key, variant, &digest, big.len())
                .is_some(),
            "an eligible document caches its inline scripts as before"
        );
        crate::resource_cache::clear_scope(scope);
    }
}
