//! Cross-platform x64 OS abstraction layer for Ferrum Browser.
//!
//! Isolates all OS-specific calls (windowing, High-DPI, clipboard, TLS/HTTPS,
//! and in-memory system font loading) behind clean safe Rust interfaces.

pub mod headless;
#[cfg(target_os = "windows")]
pub mod schannel;
#[cfg(target_os = "windows")]
pub mod windows;

use std::io::{self, Read, Write};
use std::net::TcpStream;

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
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.wait_events_timeout(timeout_ms),
            PlatformWindow::Headless(w) => w.wait_events_timeout(timeout_ms),
        }
    }

    pub fn present(&mut self, pixels_bgra: &[u32], width: u32, height: u32) {
        match self {
            #[cfg(target_os = "windows")]
            PlatformWindow::Win32(w) => w.present(pixels_bgra, width, height),
            PlatformWindow::Headless(w) => w.present(pixels_bgra, width, height),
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
        #[cfg(target_os = "windows")]
        {
            let inner = schannel::SchannelStream::connect(host, stream)?;
            Ok(Self { inner })
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (host, stream);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Native TLS backend is not yet wired for this non-Windows platform",
            ))
        }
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
