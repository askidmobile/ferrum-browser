//! Trusted fullscreen UI. This strip is outside the viewport passed to the
//! page, drawn last and receives mouse and keyboard input first.
use super::*;
use ferrum_html::NodeId;
use ferrum_layout::Rect;

const STRIP: f32 = 32.;
const EXIT_WIDTH: f32 = 116.;

pub(super) struct Session {
    owner: u32,
    generation: u64,
    manual: bool,
    element: Option<NodeId>,
    saved_scroll: Option<(f32, f32)>,
    exit_width: f32,
}

impl BrowserApp {
    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen.is_some()
    }

    fn top_layer(&self) -> Option<NodeId> {
        self.cur_tab().fullscreen_element()
    }

    pub(super) fn sync_fullscreen(&mut self, window: &mut PlatformWindow) {
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            if (i != self.active_tab || !self.window_focused)
                && tab.fullscreen_element().is_some()
            {
                tab.leave_fullscreen();
            }
        }
        let requested = self.top_layer();
        if let Some(s) = &self.fullscreen {
            if s.owner != self.cur_tab().id
                || s.generation != self.cur_tab().nav_generation
                || (!s.manual && requested.is_none())
                || !self.window_focused
            {
                self.exit_fullscreen(window);
            } else if s.element != requested {
                let before = s.element;
                let session = self.fullscreen.as_mut().unwrap();
                let tab = &mut self.tabs[self.active_tab];
                session.element = requested;
                if before.is_none() {
                    session.saved_scroll = Some((tab.scroll_x / tab.zoom, tab.scroll_y / tab.zoom));
                    tab.scroll_x = 0.;
                    tab.scroll_y = 0.;
                } else if requested.is_none() {
                    tab.restore_scroll = session.saved_scroll.take();
                }
                tab.fullscreen_layout();
                self.needs_redraw = true;
            }
        } else if requested.is_some() && self.window_focused {
            self.enter_fullscreen(window, false);
        }
    }

    fn enter_fullscreen(&mut self, window: &mut PlatformWindow, manual: bool) {
        if !window.set_fullscreen(true) {
            self.cur_tab_mut().leave_fullscreen();
            return;
        }
        let element = self.top_layer();
        let tab = &mut self.tabs[self.active_tab];
        let saved_scroll = if element.is_some() {
            let saved = (tab.scroll_x / tab.zoom, tab.scroll_y / tab.zoom);
            tab.scroll_x = 0.;
            tab.scroll_y = 0.;
            Some(saved)
        } else {
            None
        };
        self.fullscreen = Some(Session {
            owner: tab.id,
            generation: tab.nav_generation,
            manual,
            element,
            saved_scroll,
            exit_width: EXIT_WIDTH,
        });
        tab.fullscreen_layout();
        tab.cancel_pointer_drag();
        self.dragging_scrollbar = None;
        self.dragging_omnibox = false;
        self.focus = ActiveFocus::Page;
        self.suggestions.clear();
        self.context_menu = None;
        self.show_site_info = false;
        self.show_find = false;
        self.show_devtools = false;
        self.last_present_sig = None;
        self.needs_redraw = true;
        self.update_fullscreen_layout(window);
        let vp = self.chrome_layout.webpage_viewport;
        self.tabs[self.active_tab].set_viewport(
            vp.width,
            vp.height,
            self.storage.settings.dark_mode,
        );
    }

    pub(super) fn exit_fullscreen(&mut self, window: &mut PlatformWindow) {
        if let Some(s) = self.fullscreen.take() {
            if let Some(tab) = self
                .tabs
                .iter_mut()
                .find(|t| t.id == s.owner && t.nav_generation == s.generation)
            {
                tab.leave_fullscreen();
                if s.saved_scroll.is_some() {
                    tab.restore_scroll = s.saved_scroll;
                }
                tab.fullscreen_layout();
                tab.cancel_pointer_drag();
            }
            window.set_fullscreen(false);
            self.last_present_sig = None;
            let (w, h) = window.size();
            self.tabs[self.active_tab].set_viewport(
                w as f32 - crate::ui::SCROLLBAR_W,
                h as f32 - crate::ui::top_height(self.storage.settings.show_bookmark_bar),
                self.storage.settings.dark_mode,
            );
            self.needs_redraw = true;
            self.sync_omnibox_from_active_tab();
            // Do not forward the mouse-up half of a click on the exit strip.
            self.chrome_layout = ChromeLayout::default();
        } else {
            self.cur_tab_mut().leave_fullscreen();
        }
    }

    pub(super) fn fullscreen_key(
        &mut self,
        window: &mut PlatformWindow,
        key: Key,
        mods: Modifiers,
        repeat: bool,
    ) -> bool {
        let active = self.is_fullscreen() || self.top_layer().is_some();
        if key == Key::F11 && !mods.alt && !mods.ctrl {
            if !repeat {
                if active {
                    self.exit_fullscreen(window)
                } else {
                    self.enter_fullscreen(window, true)
                }
            }
            return true;
        }
        if !active {
            return false;
        }
        if key == Key::Escape {
            self.exit_fullscreen(window);
            return true;
        }
        if (mods.ctrl
            && matches!(
                key,
                Key::Tab | Key::Char('w' | 't' | 'l' | 'f' | 'r' | 'h' | 'j' | 'i' | ',' | 'o' | 'b')
            ))
            || (mods.alt && matches!(key, Key::Left | Key::Right | Key::Home))
            || (mods.alt && key == Key::Char('f'))
            || matches!(key, Key::F1 | Key::F5 | Key::F10 | Key::F12)
        {
            self.exit_fullscreen(window);
        }
        false
    }

    fn update_fullscreen_layout(&mut self, window: &mut PlatformWindow) {
        let (w, h) = window.size();
        self.chrome_layout = ChromeLayout {
            webpage_viewport: Rect {
                x: 0.,
                y: STRIP,
                width: w as f32,
                height: (h as f32 - STRIP).max(1.),
            },
            ..Default::default()
        };
        window.set_caption_drag_region(0., 0., 0.);
    }
    pub(super) fn over_exit(&self, x: f32, y: f32) -> bool {
        let Some(session) = &self.fullscreen else {
            return false;
        };
        (0.0..STRIP).contains(&y)
            && x >= self.chrome_layout.webpage_viewport.width - session.exit_width
    }
    pub(super) fn fullscreen_click(
        &mut self,
        window: &mut PlatformWindow,
        button: MouseButton,
        x: f32,
        y: f32,
        mods: Modifiers,
    ) {
        if self.over_exit(x, y) && button == MouseButton::Left {
            self.exit_fullscreen(window);
            return;
        }
        let vp = self.chrome_layout.webpage_viewport;
        if vp.contains(x, y) {
            self.tabs[self.active_tab].handle_mouse_down(vp, button, x, y, mods, &mut self.fonts);
            self.needs_redraw = true;
        }
    }
    pub(super) fn paint_fullscreen(&mut self, window: &mut PlatformWindow) {
        self.update_fullscreen_layout(window);
        let vp = self.chrome_layout.webpage_viewport;
        let vp_x = vp.x.round().max(0.0) as u32;
        let vp_y = vp.y.round().max(0.0) as u32;
        let vp_w = vp.width.round().max(1.0) as u32;
        let vp_h = vp.height.round().max(1.0) as u32;
        let vp_tuple = (vp_x, vp_y, vp_w, vp_h);
        let active_id = self.tabs[self.active_tab].id;
        let active_gen = self.tabs[self.active_tab].nav_generation;
        self.preserve_presented_viewport_before_change(Some((active_id, active_gen, vp_tuple)));
        let mut restored_overlay_boxes = Vec::new();
        self.restore_vp_underlays(&mut restored_overlay_boxes);
        let cached_vp_seq = self.presented_vp_state.and_then(|(tid, ngen, vpt, seq)| {
            (tid == active_id && ngen == active_gen && vpt == vp_tuple).then_some(seq)
        });
        let caret = self.caret_is_visible();
        let tab = &mut self.tabs[self.active_tab];
        let _ = tab.take_video_overlay_dirty();
        let _ = tab.take_frame_dirty_rows();
        let vp_damage =
            tab.paint_viewport_damage(&mut self.painter, &mut self.fonts, vp, caret, cached_vp_seq);
        tab.needs_repaint = false;
        self.presented_vp_state = vp_damage
            .new_seq
            .map(|seq| (active_id, active_gen, vp_tuple, seq));
        let lang = self.storage.settings.language;
        let s = lang.strings();
        let exit_label = s.fullscreen_exit_label();
        let exit_text_w =
            self.fonts
                .measure_text(&exit_label, crate::assets::FONT_UI, 13., 600, false, 0.);
        let exit_width = (exit_text_w + 28.)
            .max(EXIT_WIDTH)
            .min((vp.width * 0.45).max(EXIT_WIDTH));
        if let Some(session) = &mut self.fullscreen {
            session.exit_width = exit_width;
        }
        let tab_url = &self.tabs[self.active_tab].url;
        let mut origin = match tab_url.scheme.as_str() {
            "https" | "http" => tab_url.web_origin(),
            "file" => s.address_local_file.into(),
            "about" => s.address_internal_page.into(),
            _ => s.address_no_domain.into(),
        };
        let available = (vp.width - exit_width - 104.).max(0.);
        // Always retain the rightmost domain labels. Never display a page
        // title, user info, path, or script-supplied URL in this strip.
        origin = crate::ui::address::suffix(&origin, &mut self.fonts, 13., 500, available);
        let hot = self.over_exit(self.mouse_pos.0, self.mouse_pos.1);
        let painter = &mut self.painter;
        let fonts = &mut self.fonts;
        let pal = crate::ui::UiPalette::for_theme(self.storage.settings.dark_mode);
        painter.fill_rect(0., 0., vp.width, STRIP, pal.page_bg);
        painter.fill_rect(0., STRIP - 1., vp.width, 1., pal.border);
        painter.draw_text(
            fonts,
            15.,
            21.,
            "Ferrum",
            crate::assets::FONT_HEADING,
            14.,
            700,
            false,
            0.,
            pal.text,
        );
        painter.fill_rect(80., 9., 1., 14., pal.border);
        painter.draw_text(
            fonts,
            94.,
            21.,
            &origin,
            crate::assets::FONT_UI,
            13.,
            500,
            false,
            0.,
            pal.text,
        );
        let x = vp.width - exit_width;
        let btn_w = (exit_width - 6.).max(1.);
        painter.fill_rounded_rect(
            x,
            4.,
            btn_w,
            24.,
            [6.; 4],
            if hot { pal.btn_hover } else { pal.primary },
        );
        painter.draw_text(
            fonts,
            x + (btn_w - exit_text_w) * 0.5,
            21.,
            &exit_label,
            crate::assets::FONT_UI,
            13.,
            600,
            false,
            0.,
            if hot { pal.text } else { pal.on_primary },
        );
        let mut dirty_boxes = vp_damage.dirty_boxes;
        for rb in restored_overlay_boxes {
            dirty_boxes.push(rb);
        }
        if painter.width > 0 && painter.height > 0 {
            dirty_boxes.push(ferrum_platform::PixelBox {
                x: 0,
                y: 0,
                width: painter.width,
                height: (STRIP as u32).min(painter.height),
            });
        }
        // The same viewport clipping as in windowed mode leaves the trusted
        // strip above the page. Keep the NV12 plane resident so later video
        // frames can be presented without repainting the fullscreen page.
        let overlay = self.tabs[self.active_tab].active_video_overlay(vp);
        window.present_damage(
            &painter.pixels,
            painter.width,
            painter.height,
            vp_damage.gpu_shift,
            &dirty_boxes,
            overlay,
        );
        self.tabs[self.active_tab].note_video_submission(window.submitted_video());
        self.needs_redraw = false;
    }
}
