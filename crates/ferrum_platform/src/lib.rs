//! Cross-platform x64 OS abstraction layer for Ferrum Browser.
//!
//! Isolates all OS-specific calls (windowing, High-DPI, clipboard, TLS/HTTPS,
//! and in-memory system font loading) behind clean safe Rust interfaces.

#[cfg(target_os = "windows")]
pub mod d3d11;
#[cfg(windows)]
mod deadline;
pub mod files;
pub mod gamepad;
pub mod headless;
pub mod ipc;
pub mod js_kernels;
pub mod js_vm;
pub mod keystore;
pub mod media;
pub mod pixels;
pub mod pipe;
pub mod quic_crypto;
pub mod worker;
pub mod locale;
pub mod time_zone;
#[cfg(windows)]
pub mod sandbox;
#[cfg(target_os = "windows")]
pub mod schannel;
#[cfg(windows)]
pub mod shm;
pub mod socket_wait;
pub mod system;
pub mod uia;
#[cfg(target_os = "windows")]
pub mod windows;

pub use socket_wait::{SocketWaiter, SocketWaker, WaitResult};
pub use system::{DiskSpaceInfo, SystemMemoryInfo, disk_space_info, system_memory_info};

use std::io::{self, Read, Write};
use std::net::TcpStream;

/// Fill a buffer using only operating system entropy. Callers must handle
/// failure instead of silently substituting a non-cryptographic PRNG.
pub fn secure_random(bytes: &mut [u8]) -> io::Result<()> {
    #[cfg(windows)]
    {
        windows::secure_random(bytes)
    }
    #[cfg(unix)]
    {
        std::fs::File::open("/dev/urandom")?.read_exact(bytes)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = bytes;
        Err(io::Error::new(io::ErrorKind::Unsupported, "no system RNG"))
    }
}

/// A failed query must not overwrite a preference already received.
pub fn reduced_motion() -> Option<bool> {
    #[cfg(windows)]
    { windows::reduced_motion() }
    #[cfg(not(windows))]
    { None }
}

/// OS-configured vertical scroll granularity per mouse wheel detent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WheelScrollSetting {
    /// Scroll by `N` lines per wheel notch (Windows default is `3`).
    Lines(u32),
    /// Scroll one full viewport page per wheel notch (`WHEEL_PAGESCROLL`).
    Page,
}

impl Default for WheelScrollSetting {
    fn default() -> Self {
        Self::Lines(3)
    }
}

/// Queries the OS wheel scroll-lines setting (`SPI_GETWHEELSCROLLLINES` on Windows).
pub fn wheel_scroll_setting() -> WheelScrollSetting {
    #[cfg(windows)]
    { windows::wheel_scroll_setting() }
    #[cfg(not(windows))]
    { WheelScrollSetting::default() }
}

/// Physical screen size and work area in CSS pixels (`None` if unavailable).
pub fn screen_metrics() -> Option<(f64, f64, f64, f64)> {
    #[cfg(windows)]
    { windows::screen_metrics() }
    #[cfg(not(windows))]
    { None }
}

/// Active monitor vertical refresh rate in Hz (clamped to `30..=360`, default `60`).
#[inline]
pub fn display_refresh_hz() -> u32 {
    #[cfg(windows)]
    {
        windows::display_refresh_hz()
    }
    #[cfg(not(windows))]
    {
        60
    }
}

/// Target active frame interval matching the monitor refresh rate (`1 / display_refresh_hz()`).
#[inline]
pub fn frame_interval() -> std::time::Duration {
    let hz = display_refresh_hz().clamp(30, 360) as u64;
    std::time::Duration::from_nanos(1_000_000_000 / hz)
}

/// Queries `(working_set_bytes, private_commit_bytes)` for the current OS process.
pub fn current_process_memory_bytes() -> Option<(u64, u64)> {
    #[cfg(windows)]
    {
        sandbox::current_process_memory_bytes()
    }
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read_to_string("/proc/self/statm").ok()?;
        let mut parts = raw.split_whitespace();
        let _total_pages: u64 = parts.next()?.parse().ok()?;
        let resident_pages: u64 = parts.next()?.parse().ok()?;
        let shared_pages: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        const PAGE_BYTES: u64 = 4096;
        let rss = resident_pages.saturating_mul(PAGE_BYTES);
        let priv_bytes = resident_pages
            .saturating_sub(shared_pages)
            .saturating_mul(PAGE_BYTES);
        Some((rss, priv_bytes))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        None
    }
}

/// GUI builds on Windows have no stderr when opened from Explorer.
pub fn report_startup_error(message: &str) {
    #[cfg(windows)]
    windows::report_startup_error(message);
    #[cfg(not(windows))]
    eprintln!("{message}");
}

/// Logical JS call-depth cap shared by the AST dispatch (`invoke`) and the
/// v2 flat-frame stack, so runaway recursion fails identically on both
/// execution paths. Windows tolerates deep native stacks; other targets
/// keep a small explicit bound.
#[inline]
pub fn js_call_depth_cap() -> usize {
    #[cfg(windows)]
    {
        2048
    }
    #[cfg(not(windows))]
    {
        96
    }
}

/// Reserve enough space to report an exception and unwind the interpreter.
/// Native frame sizes vary with optimization level and with the script.
#[inline]
pub fn stack_is_low() -> bool {
    #[cfg(windows)]
    {
        windows::stack_remaining() < 256 * 1024
    }
    #[cfg(not(windows))]
    {
        // Other platforms use the interpreter's explicit nesting limits.
        false
    }
}

#[derive(Debug, Clone)]
pub struct WindowConfig {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub dark_mode: bool,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            title: String::from("Ferrum Browser"),
            width: 1280,
            height: 820,
            dark_mode: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorIcon {
    Default,
    Pointer,
    Text,
    Crosshair,
    ResizeNS,
    ResizeEW,
    Wait,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Backspace,
    Tab,
    Enter,
    Escape,
    Space,
    PageUp,
    PageDown,
    End,
    Home,
    Left,
    Up,
    Right,
    Down,
    Insert,
    Delete,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    Plus,
    Minus,
    Char(char),
    Unknown(u32),
}

#[derive(Debug, Clone)]
pub enum WindowEvent {
    CloseRequested,
    Resized {
        width: u32,
        height: u32,
        dpi_scale: f32,
    },
    RedrawRequested,
    MouseMove {
        x: f32,
        y: f32,
        modifiers: Modifiers,
    },
    MouseDown {
        button: MouseButton,
        x: f32,
        y: f32,
        modifiers: Modifiers,
    },
    MouseUp {
        button: MouseButton,
        x: f32,
        y: f32,
        modifiers: Modifiers,
    },
    MouseWheel {
        delta_x: f32,
        delta_y: f32,
        x: f32,
        y: f32,
        modifiers: Modifiers,
    },
    KeyDown {
        key: Key,
        code: String,
        key_code: u32,
        modifiers: Modifiers,
        repeat: bool,
    },
    KeyUp {
        key: Key,
        code: String,
        key_code: u32,
        modifiers: Modifiers,
    },
    CharInput(char),
    FocusChanged(bool),
    VisibilityChanged(bool),
}

/// Pixel-space rectangle `(x, y, width, height)` in window/viewport coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VideoRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Integer pixel box `(x, y, width, height)` for localized GPU / framebuffer updates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PixelBox {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Vertical scroll-shift inside `rect` (`dy > 0` moves content UP by `dy` rows;
/// `dy < 0` moves content DOWN by `-dy` rows).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuScrollShift {
    pub rect: PixelBox,
    pub dy: i32,
}

/// Zero-copy shared NV12 planar video buffer (Y plane at offset `0`, interleaved UV
/// plane at `uv_offset`, with byte pitches `stride_y` and `stride_uv`).
#[derive(Clone, Debug)]
pub struct Nv12Frame {
    pub width: u32,
    pub height: u32,
    pub stride_y: u32,
    pub stride_uv: u32,
    pub uv_offset: usize,
    pub bt709: bool,
    pub full_range: bool,
    pub serial: u64,
    pub data: std::sync::Arc<[u8]>,
}

impl Nv12Frame {
    /// Returns the raw Y luma plane slice (`stride_y * height` bytes) if valid.
    pub fn y_plane(&self) -> Option<&[u8]> {
        if self.width == 0 || self.height == 0 || self.stride_y < self.width {
            return None;
        }
        let len = (self.stride_y as usize).checked_mul(self.height as usize)?;
        self.data.get(..len)
    }

    /// Returns the raw interleaved UV chroma plane slice (`stride_uv * height.div_ceil(2)` bytes) if valid.
    pub fn uv_plane(&self) -> Option<&[u8]> {
        if self.width == 0 || self.height == 0 {
            return None;
        }
        let min_stride = self.width.div_ceil(2).checked_mul(2)?;
        if self.stride_uv < min_stride {
            return None;
        }
        let uv_h = self.height.div_ceil(2) as usize;
        let len = (self.stride_uv as usize).checked_mul(uv_h)?;
        let end = self.uv_offset.checked_add(len)?;
        self.data.get(self.uv_offset..end)
    }

    /// True if dimensions, strides, and backing buffer bounds are self-consistent.
    pub fn is_valid(&self) -> bool {
        self.y_plane().is_some() && self.uv_plane().is_some()
    }
}

/// Borrowed NV12 video layer descriptor for Direct3D 11 hardware YUV->BGRA compositing.
#[derive(Clone, Copy, Debug)]
pub struct GpuVideoOverlay<'a> {
    pub dst_rect: VideoRect,
    pub clip_rect: VideoRect,
    pub src_w: u32,
    pub src_h: u32,
    pub stride_y: u32,
    pub stride_uv: u32,
    pub bt709: bool,
    pub full_range: bool,
    pub serial: u64,
    pub y_plane: &'a [u8],
    pub uv_plane: &'a [u8],
}

/// Cross-platform thread-safe wakeup handle for [`PlatformWindow::wait_events_timeout`].
#[derive(Clone, Default)]
pub struct WindowWaker {
    #[cfg(target_os = "windows")]
    inner: Option<windows::WindowWaker>,
}

impl WindowWaker {
    /// Wakes the owning UI thread event loop immediately if a native window is attached.
    #[inline]
    pub fn wake(&self) {
        #[cfg(target_os = "windows")]
        if let Some(w) = &self.inner {
            w.wake();
        }
    }
}

/// Platform window handle dispatching to native Win32 x64 on Windows or Headless elsewhere.
pub enum PlatformWindow {
    #[cfg(target_os = "windows")]
    Win32(windows::Win32Window),
    Headless(headless::HeadlessWindow),
}

impl PlatformWindow {
    pub fn new(config: WindowConfig) -> Result<Self, String> {
        #[cfg(target_os = "windows")]
        {
            windows::Win32Window::new(config).map(PlatformWindow::Win32)
        }
        #[cfg(not(target_os = "windows"))]
        {
            Ok(PlatformWindow::Headless(headless::HeadlessWindow::new(config)))
        }
    }

    pub fn new_headless(config: WindowConfig) -> Self {
        PlatformWindow::Headless(headless::HeadlessWindow::new(config))
    }

    pub fn poll_events(&mut self) -> Vec<WindowEvent> {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.poll_events(),
            PlatformWindow::Headless(w) => w.poll_events(),
        }
    }

    pub fn wait_events_timeout(&mut self, timeout_ms: u32) -> Vec<WindowEvent> {
        self.wait_events_for(std::time::Duration::from_millis(timeout_ms.into()))
    }

    pub fn wait_events_for(&mut self, duration: std::time::Duration) -> Vec<WindowEvent> {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.wait_events_for(duration),
            PlatformWindow::Headless(w) => {
                w.wait_events_timeout(duration.as_nanos().div_ceil(1_000_000).min(u32::MAX as u128) as u32)
            }
        }
    }

    pub fn waker(&self) -> WindowWaker {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => WindowWaker {
                inner: Some(w.waker()),
            },
            PlatformWindow::Headless(_) => WindowWaker::default(),
        }
    }

    pub fn present(&mut self, pixels_bgra: &[u32], width: u32, height: u32) {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.present(pixels_bgra, width, height),
            PlatformWindow::Headless(w) => w.present(pixels_bgra, width, height),
        }
    }

    pub fn present_rows(
        &mut self,
        pixels_bgra: &[u32],
        width: u32,
        height: u32,
        y0: u32,
        y1: u32,
    ) {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.present_rows(pixels_bgra, width, height, y0, y1),
            PlatformWindow::Headless(w) => w.present_rows(pixels_bgra, width, height, y0, y1),
        }
    }

    pub fn present_damage(
        &mut self,
        pixels_bgra: &[u32],
        width: u32,
        height: u32,
        shift: Option<GpuScrollShift>,
        dirty_boxes: &[PixelBox],
        video: Option<GpuVideoOverlay<'_>>,
    ) {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => {
                w.present_damage(pixels_bgra, width, height, shift, dirty_boxes, video)
            }
            PlatformWindow::Headless(w) => {
                let _ = video;
                w.present_damage(pixels_bgra, width, height, shift, dirty_boxes);
            }
        }
    }

    /// True when the native window backend supports hardware GPU NV12 video compositing.
    pub fn supports_gpu_video_overlay(&self) -> bool {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.supports_gpu_video_overlay(),
            PlatformWindow::Headless(_) => false,
        }
    }

    /// Uploads dirty rows `[y0, y1)` of the BGRA UI/webpage framebuffer and optionally
    /// composites an NV12 GPU video layer underneath punched transparent `<video>` holes.
    pub fn present_with_video(
        &mut self,
        pixels_bgra: &[u32],
        width: u32,
        height: u32,
        y0: u32,
        y1: u32,
        video: Option<GpuVideoOverlay<'_>>,
    ) {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => {
                w.present_with_video(pixels_bgra, width, height, y0, y1, video)
            }
            PlatformWindow::Headless(w) => {
                let _ = (y0, y1, video);
                w.present(pixels_bgra, width, height);
            }
        }
    }

    /// Returns the video serial from the last successful GPU submission.
    /// This is a local observation and never waits for monitor scanout.
    pub fn submitted_video(&self) -> Option<u64> {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.submitted_video(),
            PlatformWindow::Headless(_) => None,
        }
    }

    /// Fast-path video-only presentation updating ONLY the NV12 GPU textures against
    /// the already-resident UI texture. Returns `false` if a full UI+video present is needed.
    pub fn present_video_only(&mut self, video: GpuVideoOverlay<'_>) -> bool {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.present_video_only(video),
            PlatformWindow::Headless(_) => {
                let _ = video;
                false
            }
        }
    }

    pub fn set_title(&mut self, title: &str) {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.set_title(title),
            PlatformWindow::Headless(w) => w.set_title(title),
        }
    }

    pub fn set_cursor(&mut self, cursor: CursorIcon) {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.set_cursor(cursor),
            PlatformWindow::Headless(w) => w.set_cursor(cursor),
        }
    }

    pub fn set_dark_mode(&mut self, dark: bool) {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.set_dark_mode(dark),
            PlatformWindow::Headless(w) => w.set_dark_mode(dark),
        }
    }

    pub fn size(&self) -> (u32, u32) {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.size(),
            PlatformWindow::Headless(w) => w.size(),
        }
    }

    pub fn dpi_scale(&self) -> f32 {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.dpi_scale(),
            PlatformWindow::Headless(w) => w.dpi_scale(),
        }
    }

    pub fn set_caption_drag_region(&mut self, x0: f32, x1: f32, height: f32) {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.set_caption_drag_region(x0, x1, height),
            PlatformWindow::Headless(w) => w.set_caption_drag_region(x0, x1, height),
        }
    }

    pub fn minimize(&mut self) {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.minimize(),
            PlatformWindow::Headless(w) => w.minimize(),
        }
    }

    pub fn set_fullscreen(&mut self, enter: bool) -> bool {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.set_fullscreen(enter),
            PlatformWindow::Headless(_) => { let _ = enter; true },
        }
    }

    pub fn toggle_maximize(&mut self) {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.toggle_maximize(),
            PlatformWindow::Headless(w) => w.toggle_maximize(),
        }
    }

    pub fn is_maximized(&self) -> bool {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.is_maximized(),
            PlatformWindow::Headless(w) => w.is_maximized(),
        }
    }

    /// Publishes the active document's accessibility tree snapshot for OS screen readers (UIA).
    pub fn set_accessibility_tree(&mut self, snapshot: uia::UiaSnapshot) {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.set_accessibility_tree(snapshot),
            PlatformWindow::Headless(_) => {
                let _ = snapshot;
            }
        }
    }
}

/// Cross-platform system clipboard access.
pub struct Clipboard;

impl Clipboard {
    pub fn get_text() -> Option<String> {
        #[cfg(target_os = "windows")]
        {
            windows::clipboard_get_text()
        }
        #[cfg(not(target_os = "windows"))]
        {
            headless::clipboard_get_text()
        }
    }

    pub fn set_text(text: &str) -> bool {
        #[cfg(target_os = "windows")]
        {
            windows::clipboard_set_text(text)
        }
        #[cfg(not(target_os = "windows"))]
        {
            headless::clipboard_set_text(text)
        }
    }
}

/// Check an exclusively owned blocking socket before reusing it. EOF,
/// pending input and errors all require the caller to handle the socket
/// before it can be assigned a new HTTP request.
pub fn tcp_idle(tcp: &mut TcpStream) -> io::Result<bool> {
    tcp.set_nonblocking(true)?;
    let peek = tcp.peek(&mut [0]);
    tcp.set_nonblocking(false)?;
    match peek {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(true),
        Err(e) => Err(e),
        Ok(_) => Ok(false),
    }
}

/// Cross-platform TLS client stream wrapping a `TcpStream`.
pub struct TlsStream {
    #[cfg(target_os = "windows")]
    inner: schannel::SchannelStream,
    #[cfg(not(target_os = "windows"))]
    #[allow(dead_code)]
    inner: TcpStream,
}

impl TlsStream {
    pub fn connect(host: &str, stream: TcpStream) -> io::Result<Self> {
        Self::connect_alpn_partitioned(host, stream, &[], "")
    }

    pub fn connect_partitioned(host: &str, stream: TcpStream, partition: &str) -> io::Result<Self> {
        Self::connect_alpn_partitioned(host, stream, &[], partition)
    }

    pub fn connect_alpn(host: &str, stream: TcpStream, protocols: &[&[u8]]) -> io::Result<Self> {
        Self::connect_alpn_partitioned(host, stream, protocols, "")
    }

    pub fn connect_alpn_partitioned(
        host: &str,
        stream: TcpStream,
        protocols: &[&[u8]],
        partition: &str,
    ) -> io::Result<Self> {
        #[cfg(target_os = "windows")]
        {
            let inner =
                schannel::SchannelStream::connect_alpn_partitioned(host, stream, protocols, partition)?;
            Ok(Self { inner })
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (host, stream, protocols, partition);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Native TLS backend is not yet wired for this non-Windows platform",
            ))
        }
    }

    /// Connects using TLS 1.2 only (still requiring strong ciphers >= 128-bit and
    /// OS certificate validation) for safe retry when a TLS 1.3 handshake is reset.
    pub fn connect_alpn_tls12_partitioned(
        host: &str,
        stream: TcpStream,
        protocols: &[&[u8]],
        partition: &str,
    ) -> io::Result<Self> {
        #[cfg(target_os = "windows")]
        {
            let inner = schannel::SchannelStream::connect_alpn_tls12_partitioned(
                host, stream, protocols, partition,
            )?;
            Ok(Self { inner })
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (host, stream, protocols, partition);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Native TLS backend is not yet wired for this non-Windows platform",
            ))
        }
    }

    pub fn negotiated_protocol(&self) -> &[u8] {
        #[cfg(target_os = "windows")]
        { self.inner.negotiated_protocol() }
        #[cfg(not(target_os = "windows"))]
        { &[] }
    }

    pub fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        self.inner.set_read_timeout(timeout)
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.inner.set_nonblocking(nonblocking)
    }

    pub fn tcp_ref(&self) -> &TcpStream {
        #[cfg(target_os = "windows")]
        { self.inner.tcp_ref() }
        #[cfg(not(target_os = "windows"))]
        { &self.inner }
    }

    /// True if decrypted application data or EOF is already buffered locally
    /// without needing to wait on the underlying TCP socket.
    pub fn has_buffered_data(&self) -> bool {
        #[cfg(target_os = "windows")]
        { self.inner.has_buffered_data() }
        #[cfg(not(target_os = "windows"))]
        { false }
    }

    /// Also check decrypted and partially received TLS records. A quiet TCP
    /// socket by itself does not imply that all application data was read.
    pub fn is_idle(&mut self) -> io::Result<bool> {
        #[cfg(target_os = "windows")]
        { self.inner.is_idle() }
        #[cfg(not(target_os = "windows"))]
        { tcp_idle(&mut self.inner) }
    }

    pub fn connection_summary(&self) -> String {
        #[cfg(target_os = "windows")]
        {
            let ci = self.inner.connection_info();
            if ci.cipher_bits > 0 {
                format!("{} ({}-bit)", ci.protocol, ci.cipher_bits)
            } else {
                ci.protocol.clone()
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            String::from("TLS")
        }
    }
}

impl Read for TlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Write for TlsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Cross-platform in-memory system TrueType font table loader.
/// Does not touch filesystem paths outside the project directory.
pub struct SystemFonts;

impl SystemFonts {
    /// Attempts to load a standalone TrueType (`.ttf`) byte buffer for the requested
    /// font family, weight, and style directly from the OS font subsystem in memory.
    pub fn load_font_ttf(family: &str, bold: bool, italic: bool) -> Option<Vec<u8>> {
        #[cfg(target_os = "windows")]
        {
            windows::load_system_font_ttf(family, bold, italic)
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (family, bold, italic);
            None
        }
    }
}
