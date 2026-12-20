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
    pub last_scroll_shift: Option<crate::GpuScrollShift>,
    pub last_damage_boxes: Vec<crate::PixelBox>,
    pub present_count: u64,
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
            last_scroll_shift: None,
            last_damage_boxes: Vec::new(),
            present_count: 0,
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
        let w = width.max(1);
        let h = height.max(1);
        let count = (w as usize).saturating_mul(h as usize);
        self.width = w;
        self.height = h;
        self.framebuffer.clear();
        self.framebuffer
            .extend_from_slice(&pixels_bgra[..count.min(pixels_bgra.len())]);
        self.last_scroll_shift = None;
        self.last_damage_boxes.clear();
        self.last_damage_boxes.push(crate::PixelBox {
            x: 0,
            y: 0,
            width: w,
            height: h,
        });
        self.present_count += 1;
    }

    pub fn present_rows(
        &mut self,
        pixels_bgra: &[u32],
        width: u32,
        height: u32,
        y0: u32,
        y1: u32,
    ) {
        let box_all = crate::PixelBox {
            x: 0,
            y: y0.min(height),
            width,
            height: y1.min(height).saturating_sub(y0.min(height)),
        };
        self.present_damage(pixels_bgra, width, height, None, &[box_all]);
    }

    pub fn present_damage(
        &mut self,
        pixels_bgra: &[u32],
        width: u32,
        height: u32,
        shift: Option<crate::GpuScrollShift>,
        dirty_boxes: &[crate::PixelBox],
    ) {
        let w = width.max(1);
        let h = height.max(1);
        let Some(count) = (w as usize).checked_mul(h as usize) else {
            return;
        };
        if pixels_bgra.len() < count {
            return;
        }
        if self.width != w || self.height != h || self.framebuffer.len() != count {
            self.present(pixels_bgra, w, h);
            return;
        }
        self.last_scroll_shift = shift;
        self.last_damage_boxes.clear();
        self.last_damage_boxes.extend_from_slice(dirty_boxes);
        self.present_count += 1;
        if let Some(sh) = shift {
            let rx = (sh.rect.x as usize).min(w as usize);
            let ry = (sh.rect.y as usize).min(h as usize);
            let rw = (sh.rect.width as usize).min(w as usize - rx);
            let rh = (sh.rect.height as usize).min(h as usize - ry);
            if rw > 0 && rh > 0 && sh.dy != 0 {
                crate::pixels::shift_rect_rows(
                    &mut self.framebuffer,
                    w as usize,
                    rx,
                    ry,
                    rw,
                    rh,
                    sh.dy as isize,
                );
            }
        }
        for b in dirty_boxes {
            let x0 = (b.x as usize).min(w as usize);
            let y0 = (b.y as usize).min(h as usize);
            let x1 = b.x.saturating_add(b.width).min(w) as usize;
            let y1 = b.y.saturating_add(b.height).min(h) as usize;
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            let stride = w as usize;
            if x0 == 0 && x1 == stride {
                let start = y0 * stride;
                let end = y1 * stride;
                self.framebuffer[start..end].copy_from_slice(&pixels_bgra[start..end]);
            } else {
                for row in y0..y1 {
                    let s = row * stride + x0;
                    let e = row * stride + x1;
                    self.framebuffer[s..e].copy_from_slice(&pixels_bgra[s..e]);
                }
            }
        }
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
