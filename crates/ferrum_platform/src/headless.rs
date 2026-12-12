//! Headless / portable fallback platform backend used in automated tests
//! and non-Windows targets prior to native windowing bring-up.

use crate::{CursorIcon, WindowConfig, WindowEvent};
use std::sync::Mutex;
use std::time::Duration;

static HEADLESS_CLIPBOARD: Mutex<Option<String>> = Mutex::new(None);

pub struct HeadlessWindow {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub dark_mode: bool,
    pub cursor: CursorIcon,
    pub framebuffer: Vec<u32>,
    pub queued_events: Vec<WindowEvent>,
}

impl HeadlessWindow {
    pub fn new(config: WindowConfig) -> Self {
        let len = (config.width as usize).saturating_mul(config.height as usize);
        Self {
            title: config.title,
            width: config.width.max(1),
            height: config.height.max(1),
            dark_mode: config.dark_mode,
            cursor: CursorIcon::Default,
            framebuffer: vec![0; len],
            queued_events: Vec::new(),
        }
    }

    pub fn push_event(&mut self, event: WindowEvent) {
        self.queued_events.push(event);
    }

    pub fn poll_events(&mut self) -> Vec<WindowEvent> {
        std::mem::take(&mut self.queued_events)
    }

    pub fn wait_events_timeout(&mut self, timeout_ms: u32) -> Vec<WindowEvent> {
        if self.queued_events.is_empty() && timeout_ms > 0 {
            std::thread::sleep(Duration::from_millis(timeout_ms.min(16) as u64));
        }
        self.poll_events()
    }

    pub fn present(&mut self, pixels_bgra: &[u32], width: u32, height: u32) {
        self.width = width.max(1);
        self.height = height.max(1);
        self.framebuffer.clear();
        self.framebuffer.extend_from_slice(pixels_bgra);
    }

    pub fn set_title(&mut self, title: &str) {
        self.title.clear();
        self.title.push_str(title);
    }

    pub fn set_cursor(&mut self, cursor: CursorIcon) {
        self.cursor = cursor;
    }

    pub fn set_dark_mode(&mut self, dark: bool) {
        self.dark_mode = dark;
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn dpi_scale(&self) -> f32 {
        1.0
    }

    pub fn set_caption_drag_region(&mut self, _x0: f32, _x1: f32, _height: f32) {}

    pub fn minimize(&mut self) {}

    pub fn toggle_maximize(&mut self) {}

    pub fn is_maximized(&self) -> bool {
        false
    }
}

pub fn clipboard_get_text() -> Option<String> {
    HEADLESS_CLIPBOARD.lock().ok().and_then(|g| g.clone())
}

pub fn clipboard_set_text(text: &str) -> bool {
    if let Ok(mut g) = HEADLESS_CLIPBOARD.lock() {
        *g = Some(text.to_string());
        true
    } else {
        false
    }
}
