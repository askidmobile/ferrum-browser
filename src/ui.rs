//! Custom-designed, vector-rendered Browser UI Chrome for Ferrum Browser:
//! - Multi-tab strip with favicons, active elevation, close & new-tab buttons
//! - Navigation toolbar (Back, Forward, Reload/Stop, Home)
//! - Interactive Omnibox (HTTPS lock badge, full Unicode selection/clipboard, Bookmark star, Autocomplete dropdown)
//! - Quick Bookmarks Bar & Animated Loading Progress Bar
//! - Custom draggable Vertical Scrollbar, Floating Find-in-Page Bar (`Ctrl+F`), Hovered Link Pill
//! - Docked DevTools Inspector (`F12`: Live DOM Elements + Computed CSS, Interactive JS Console REPL, Network Monitor)

pub(crate) mod address;
mod menu;
pub use menu::{BrowserCommand, MenuPage};
pub(crate) mod site_info;
use crate::storage::BrowserStorage;
use crate::tab::Tab;
use ferrum_html::NodeId;
use ferrum_js::LogLevel;
use ferrum_layout::Rect;
use ferrum_platform::{Clipboard, Key, Modifiers};
use ferrum_render::{FontSystem, Painter};

pub const TAB_BAR_H: f32 = 38.0;
pub const TOOLBAR_H: f32 = 44.0;
pub const BOOKMARK_BAR_H: f32 = 30.0;
pub const CHROME_TOP_H: f32 = TAB_BAR_H + TOOLBAR_H + BOOKMARK_BAR_H;
pub const fn top_height(bookmarks: bool) -> f32 {
    if bookmarks { CHROME_TOP_H } else { TAB_BAR_H + TOOLBAR_H }
}
pub const SCROLLBAR_W: f32 = 12.0;
pub const DEVTOOLS_W: f32 = 390.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveFocus {
    Page,
    Omnibox,
    FindBar,
    ConsoleRepl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevToolsTab {
    Elements,
    Console,
    Network,
}

#[derive(Clone, Copy)]
pub struct UiPalette {
    pub tab_strip_bg: [u8; 4],
    pub tab_inactive_bg: [u8; 4],
    pub tab_hover_bg: [u8; 4],
    pub toolbar_bg: [u8; 4],
    pub omnibox_bg: [u8; 4],
    pub omnibox_focus_border: [u8; 4],
    pub border: [u8; 4],
    pub text: [u8; 4],
    pub muted: [u8; 4],
    pub btn_hover: [u8; 4],
    pub accent: [u8; 4],
    pub selection_bg: [u8; 4],
    pub ok_green: [u8; 4],
    pub star_gold: [u8; 4],
}

impl UiPalette {
    pub fn for_theme(dark: bool) -> Self {
        if dark {
            Self {
                tab_strip_bg: [13, 15, 21, 255],
                tab_inactive_bg: [20, 23, 32, 255],
                tab_hover_bg: [28, 32, 44, 255],
                toolbar_bg: [24, 27, 36, 255],
                omnibox_bg: [15, 17, 24, 255],
                omnibox_focus_border: [59, 130, 246, 255],
                border: [44, 51, 71, 255],
                text: [241, 245, 249, 255],
                muted: [148, 163, 184, 255],
                btn_hover: [39, 45, 61, 255],
                accent: [59, 130, 246, 255],
                selection_bg: [59, 130, 246, 120],
                ok_green: [16, 185, 129, 255],
                star_gold: [250, 204, 21, 255],
            }
        } else {
            Self {
                tab_strip_bg: [226, 232, 240, 255],
                tab_inactive_bg: [236, 240, 246, 255],
                tab_hover_bg: [244, 247, 252, 255],
                toolbar_bg: [255, 255, 255, 255],
                omnibox_bg: [241, 245, 249, 255],
                omnibox_focus_border: [37, 99, 235, 255],
                border: [203, 213, 225, 255],
                text: [15, 23, 42, 255],
                muted: [100, 116, 139, 255],
                btn_hover: [226, 232, 240, 255],
                accent: [37, 99, 235, 255],
                selection_bg: [37, 99, 235, 90],
                ok_green: [5, 150, 105, 255],
                star_gold: [234, 179, 8, 255],
            }
        }
    }
}

/// UTF-8 character-indexed single-line text editor supporting selection, caret positioning, and clipboard.
#[derive(Debug, Clone, Default)]
pub struct TextInput {
    pub text: String,
    pub cursor: usize,
    pub anchor: usize,
    // Pixel offset of the last painted editor. Hit testing and drag
    // selection must use that exact viewport, even after End or Ctrl+L.
    viewport_x: std::cell::Cell<f32>,
}

impl TextInput {
    pub fn set_text(&mut self, s: &str) {
        self.viewport_x.set(0.);
        self.text.clear();
        self.text.push_str(s);
        let len = self.char_len();
        self.cursor = len;
        self.anchor = len;
    }

    pub fn char_len(&self) -> usize {
        self.text.chars().count()
    }

    fn char_to_byte(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.text.len())
    }

    pub fn selection_range(&self) -> Option<(usize, usize)> {
        if self.cursor == self.anchor {
            None
        } else {
            Some((self.cursor.min(self.anchor), self.cursor.max(self.anchor)))
        }
    }

    pub fn select_all(&mut self) {
        self.viewport_x.set(0.);
        self.anchor = 0;
        self.cursor = self.char_len();
    }

    pub fn selected_text(&self) -> Option<String> {
        let (s, e) = self.selection_range()?;
        let bs = self.char_to_byte(s);
        let be = self.char_to_byte(e);
        Some(self.text[bs..be].to_owned())
    }

    pub fn delete_selection(&mut self) -> bool {
        if let Some((s, e)) = self.selection_range() {
            let bs = self.char_to_byte(s);
            let be = self.char_to_byte(e);
            self.text.replace_range(bs..be, "");
            self.cursor = s;
            self.anchor = s;
            true
        } else {
            false
        }
    }

    pub fn insert_str(&mut self, ins: &str) {
        let clean: String = ins.chars().filter(|&c| c != '\r' && c != '\n').collect();
        self.delete_selection();
        let b = self.char_to_byte(self.cursor);
        self.text.insert_str(b, &clean);
        self.cursor += clean.chars().count();
        self.anchor = self.cursor;
    }

    fn adjacent(&self, right:bool, word:bool)->usize{
        use ferrum_net::unicode::breaks::*;
        let b=self.char_to_byte(self.cursor);
        let target=if word{word_position(&self.text,b,right)}
            else if right{next_grapheme(&self.text,b)}
            else{previous_grapheme(&self.text,b)};
        self.text[..target].chars().count()
    }
    pub fn handle_key(&mut self, key: Key, mods: Modifiers) -> bool {
        if mods.ctrl && !mods.alt {
            match key {
                Key::Char('a') => {
                    self.select_all();
                    return true;
                }
                Key::Char('c') => {
                    if let Some(sel) = self.selected_text() {
                        Clipboard::set_text(&sel);
                    }
                    return true;
                }
                Key::Char('x') => {
                    if let Some(sel) = self.selected_text() {
                        Clipboard::set_text(&sel);
                        self.delete_selection();
                    }
                    return true;
                }
                Key::Char('v') => {
                    if let Some(clip) = Clipboard::get_text() {
                        self.insert_str(&clip);
                    }
                    return true;
                }
                _ => {}
            }
        }

        let len = self.char_len();
        match key {
            Key::Backspace => {
                if !self.delete_selection() && self.cursor > 0 {
                    let from=self.adjacent(false,mods.ctrl);
                    let b0 = self.char_to_byte(from);
                    let b1 = self.char_to_byte(self.cursor);
                    self.text.replace_range(b0..b1, "");
                    self.cursor = from;
                    self.anchor = self.cursor;
                }
                true
            }
            Key::Delete => {
                if !self.delete_selection() && self.cursor < len {
                    let b0 = self.char_to_byte(self.cursor);
                    let b1 = self.char_to_byte(self.adjacent(true,mods.ctrl));
                    self.text.replace_range(b0..b1, "");
                }
                true
            }
            Key::Left => {
                if !mods.shift
                    && let Some((s, _)) = self.selection_range()
                {
                    self.cursor = s;
                    self.anchor = s;
                } else if self.cursor > 0 {
                    self.cursor = self.adjacent(false,mods.ctrl);
                    if !mods.shift {
                        self.anchor = self.cursor;
                    }
                }
                true
            }
            Key::Right => {
                if !mods.shift
                    && let Some((_, e)) = self.selection_range()
                {
                    self.cursor = e;
                    self.anchor = e;
                } else if self.cursor < len {
                    self.cursor = self.adjacent(true,mods.ctrl);
                    if !mods.shift {
                        self.anchor = self.cursor;
                    }
                }
                true
            }
            Key::Home => {
                self.cursor = 0;
                if !mods.shift {
                    self.anchor = 0;
                }
                true
            }
            Key::End => {
                self.cursor = len;
                if !mods.shift {
                    self.anchor = len;
                }
                true
            }
            _ => false,
        }
    }

    pub fn set_cursor_from_x(
        &mut self,
        rel_x: f32,
        fonts: &mut FontSystem,
        family: &str,
        size_px: f32,
        extend_selection: bool,
    ) {
        let positions = fonts.char_x_positions(&self.text, family, size_px, 400, false, 0.0);
        let rel_x=rel_x+self.viewport_x.get();
        let mut best_idx = 0usize;
        let mut best_dist = f32::INFINITY;
        for (i, _) in ferrum_render::text::caret_stops(&self.text) {
            let Some(&px)=positions.get(i) else{break};
            let d = (px - rel_x).abs();
            if d < best_dist {
                best_dist = d;
                best_idx = i;
            }
        }
        self.cursor = best_idx;
        if !extend_selection {
            self.anchor = best_idx;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextMenuAction {
    Browser(BrowserCommand),
    Back,
    Forward,
    Reload,
    OpenLinkNewTab(String),
    CopyLink(String),
    CopySelection,
    ViewSource,
    InspectElement(Option<NodeId>),
}

#[derive(Debug, Clone)]
pub struct ContextMenu {
    pub x: f32,
    pub y: f32,
    pub items: Vec<(String, ContextMenuAction)>,
    pub page: Option<MenuPage>,
    pub selected: Option<usize>,
    pub(crate) hints: Vec<String>,
}

/// Interactive hit-regions computed each frame for crisp 1:1 UI clicking & hover highlights.
#[derive(Default)]
pub struct ChromeLayout {
    pub tab_rects: Vec<(usize, Rect, Rect)>, // (real_tab_idx, tab_rect, close_btn_rect)
    pub new_tab_btn: Rect,
    pub win_min_btn: Rect,
    pub win_max_btn: Rect,
    pub win_close_btn: Rect,
    pub caption_drag_x0: f32,
    pub caption_drag_x1: f32,
    pub back_btn: Rect,
    pub fwd_btn: Rect,
    pub reload_btn: Rect,
    pub home_btn: Rect,
    pub omnibox_rect: Rect,
    pub lock_btn: Rect,
    pub star_btn: Rect,
    pub zoom_out_btn: Rect,
    pub zoom_reset_btn: Rect,
    pub zoom_in_btn: Rect,
    pub find_btn: Rect,
    pub theme_btn: Rect,
    pub devtools_btn: Rect,
    pub menu_btn: Rect,
    pub bookmark_chips: Vec<(Rect, String)>,
    pub bookmark_labels: Vec<String>,
    pub suggestion_rows: Vec<(Rect, String)>,
    pub site_info_rect: Rect,
    pub site_info_clear_btn: Rect,
    pub site_info_cache: Rect,
    pub site_info_cancel: Rect,
    pub site_info_confirm: Rect,
    pub context_menu_rect: Rect,
    pub context_menu_rows: Vec<(Rect, ContextMenuAction)>,
    pub find_box_rect: Rect,
    pub find_prev_btn: Rect,
    pub find_next_btn: Rect,
    pub find_close_btn: Rect,
    pub scrollbar_track: Rect,
    pub scrollbar_thumb: Rect,
    pub devtools_rect: Rect,
    pub devtools_tab_btns: [Rect; 3],
    pub devtools_repl_rect: Rect,
    pub webpage_viewport: Rect,
}

impl ChromeLayout {
    #[allow(clippy::too_many_arguments)]
    pub fn compute(
        win_w: f32,
        win_h: f32,
        tab_count: usize,
        active_tab: usize,
        bookmarks: &[crate::storage::Bookmark],
        show_bookmarks: bool,
        suggestions: &[(String, String)],
        show_find: bool,
        show_devtools: bool,
        show_site_info: bool,
        context_menu: Option<&ContextMenu>,
        fonts: &mut FontSystem,
    ) -> Self {
        let mut cl = Self::default();

        // 1. Tab Strip (`0..38`) with native-style window caption controls (`—`, `□`, `✕`) on the right
        let win_btn_w = 46.0f32;
        let win_controls_w = win_btn_w * 3.0;
        let win_ctrl_x = (win_w - win_controls_w).max(0.0);
        cl.win_min_btn = Rect { x: win_ctrl_x, y: 0.0, width: win_btn_w, height: TAB_BAR_H };
        cl.win_max_btn = Rect { x: win_ctrl_x + win_btn_w, y: 0.0, width: win_btn_w, height: TAB_BAR_H };
        cl.win_close_btn = Rect { x: win_ctrl_x + win_btn_w * 2.0, y: 0.0, width: win_btn_w, height: TAB_BAR_H };

        let max_tab_area = (win_ctrl_x - 76.0).max(120.0);
        let max_visible = ((max_tab_area / 110.0).floor() as usize).max(1);
        let visible_count = tab_count.min(max_visible).max(1);
        let start_idx = if tab_count <= max_visible {
            0
        } else {
            active_tab
                .saturating_sub(max_visible / 2)
                .min(tab_count - max_visible)
        };
        let end_idx = (start_idx + visible_count).min(tab_count);
        let tab_w = (max_tab_area / (visible_count as f32)).clamp(110.0, 215.0);
        let mut tx = 8.0f32;
        for real_idx in start_idx..end_idx {
            let tr = Rect {
                x: tx,
                y: 6.0,
                width: tab_w - 4.0,
                height: TAB_BAR_H - 6.0,
            };
            let cr = Rect {
                x: tr.x + tr.width - 24.0,
                y: tr.y + 7.0,
                width: 18.0,
                height: 18.0,
            };
            cl.tab_rects.push((real_idx, tr, cr));
            tx += tab_w;
        }
        cl.new_tab_btn = Rect {
            x: tx + 2.0,
            y: 9.0,
            width: 26.0,
            height: 26.0,
        };
        cl.caption_drag_x0 = cl.new_tab_btn.x + cl.new_tab_btn.width + 4.0;
        cl.caption_drag_x1 = win_ctrl_x;

        // 2. Navigation Toolbar (`38..82`)
        let ty = TAB_BAR_H + 6.0;
        cl.back_btn = Rect { x: 10.0, y: ty, width: 32.0, height: 32.0 };
        cl.fwd_btn = Rect { x: 46.0, y: ty, width: 32.0, height: 32.0 };
        cl.reload_btn = Rect { x: 82.0, y: ty, width: 32.0, height: 32.0 };
        let mut omni_x = 122.;
        if win_w >= 460. {
            cl.home_btn = Rect { x: 118.0, y: ty, width: 32.0, height: 32.0 };
            omni_x = 158.;
        }
        // Reserve the menu first. Compact windows can still reach actions
        // that no longer fit alongside a readable address field.
        let mut right = win_w - 8.;
        let mut icon = || {
            let r = Rect {x: right - 32., y: ty, width: 32., height: 32.};
            right -= 36.;
            r
        };
        cl.menu_btn = icon();
        if win_w >= 760. { cl.devtools_btn = icon(); }
        if win_w >= 550. { cl.theme_btn = icon(); }
        if win_w >= 460. { cl.find_btn = icon(); }
        if win_w >= 680. {
            right -= 108.;
            cl.zoom_out_btn = Rect { x: right, y: ty + 2.0, width: 26.0, height: 28.0 };
            cl.zoom_reset_btn = Rect { x: right + 28., y: ty + 2.0, width: 48.0, height: 28.0 };
            cl.zoom_in_btn = Rect { x: right + 78., y: ty + 2.0, width: 26.0, height: 28.0 };
        }
        let omni_w = (right - omni_x - 6.).max(100.);
        cl.omnibox_rect = Rect {
            x: omni_x,
            y: ty,
            width: omni_w,
            height: 32.0,
        };
        cl.lock_btn = Rect {
            x: omni_x + 3.0,
            y: ty + 4.0,
            width: 24.0,
            height: 24.0,
        };
        cl.star_btn = Rect {
            x: omni_x + omni_w - 30.0,
            y: ty + 4.0,
            width: 24.0,
            height: 24.0,
        };

        if show_site_info {
            site_info::layout(&mut cl,win_w);
        }

        if let Some(cm) = context_menu {
            menu::layout(&mut cl, cm, win_w, win_h);
        }

        // 3. Bookmarks Bar (`82..112`)
        let by = TAB_BAR_H + TOOLBAR_H + 3.0;
        let mut bx = 10.0f32;
        for b in if show_bookmarks { bookmarks } else { &[] } {
            let Some(url) = crate::storage::links::native_destination(&b.url) else { continue; };
            let title = crate::storage::links::text(&b.title, 128);
            let tw = fonts.measure_text(&title, "Segoe UI", 12.5, 500, false, 0.0);
            let chip_w = (tw + 20.0).min(180.0);
            if bx + chip_w > win_w - 10.0 {
                break;
            }
            cl.bookmark_chips.push((
                Rect {
                    x: bx,
                    y: by,
                    width: chip_w,
                    height: 24.0,
                },
                url.to_string(),
            ));
            cl.bookmark_labels.push(title);
            bx += chip_w + 6.0;
        }

        // 4. Webpage Viewport + DevTools + Scrollbar
        let content_y = top_height(show_bookmarks);
        let content_h = (win_h - content_y).max(60.0);
        let dt_w = if show_devtools && win_w > 640.0 {
            DEVTOOLS_W.min(win_w * 0.45)
        } else {
            0.0
        };

        if dt_w > 0.0 {
            let dx = win_w - dt_w;
            cl.devtools_rect = Rect {
                x: dx,
                y: content_y,
                width: dt_w,
                height: content_h,
            };
            let tab_btn_w = (dt_w - 16.0) / 3.0;
            for i in 0..3 {
                cl.devtools_tab_btns[i] = Rect {
                    x: dx + 8.0 + (i as f32) * tab_btn_w,
                    y: content_y + 6.0,
                    width: tab_btn_w - 4.0,
                    height: 26.0,
                };
            }
            cl.devtools_repl_rect = Rect {
                x: dx + 8.0,
                y: content_y + content_h - 36.0,
                width: dt_w - 16.0,
                height: 28.0,
            };
        }

        let page_area_w = (win_w - dt_w - SCROLLBAR_W).max(80.0);
        cl.webpage_viewport = Rect {
            x: 0.0,
            y: content_y,
            width: page_area_w,
            height: content_h,
        };
        cl.scrollbar_track = Rect {
            x: page_area_w,
            y: content_y,
            width: SCROLLBAR_W,
            height: content_h,
        };

        // 5. Floating Omnibox Autocomplete Suggestions
        for (i, (_, url)) in suggestions.iter().take(6).enumerate() {
            cl.suggestion_rows.push((
                Rect {
                    x: cl.omnibox_rect.x,
                    y: cl.omnibox_rect.y + cl.omnibox_rect.height + 4.0 + (i as f32) * 32.0,
                    width: cl.omnibox_rect.width,
                    height: 32.0,
                },
                url.clone(),
            ));
        }

        // 6. Floating Find-in-Page Bar (`Ctrl+F`)
        if show_find {
            let fw = 320.0f32.min(page_area_w - 20.0);
            let fx = (page_area_w - fw - 14.0).max(8.0);
            let fy = content_y + 10.0;
            cl.find_box_rect = Rect {
                x: fx,
                y: fy,
                width: fw,
                height: 36.0,
            };
            cl.find_prev_btn = Rect { x: fx + fw - 84.0, y: fy + 6.0, width: 24.0, height: 24.0 };
            cl.find_next_btn = Rect { x: fx + fw - 58.0, y: fy + 6.0, width: 24.0, height: 24.0 };
            cl.find_close_btn = Rect { x: fx + fw - 30.0, y: fy + 6.0, width: 24.0, height: 24.0 };
        }

        cl
    }
}

pub struct ChromeRenderState<'a> {
    pub tabs: &'a [Tab],
    pub active_tab: usize,
    pub storage: &'a BrowserStorage,
    pub omnibox: &'a TextInput,
    pub find_input: &'a TextInput,
    pub repl_input: &'a TextInput,
    pub focus: ActiveFocus,
    pub suggestions: &'a [(String, String)],
    pub selected_suggestion: Option<usize>,
    pub show_find: bool,
    pub show_devtools: bool,
    pub show_site_info: bool,
    pub(crate) panel: Option<&'a site_info::Panel>,
    pub context_menu: Option<&'a ContextMenu>,
    pub devtools_tab: DevToolsTab,
    pub mouse_pos: (f32, f32),
    pub anim_phase: f32,
    pub caret_visible: bool,
    pub is_maximized: bool,
}

pub fn paint_browser_chrome(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    layout: &mut ChromeLayout,
    state: ChromeRenderState<'_>,
) {
    let dark = state.storage.settings.dark_mode;
    let pal = UiPalette::for_theme(dark);
    let (mx, my) = state.mouse_pos;
    let active = &state.tabs[state.active_tab];

    // 1. Tab Strip Background
    painter.fill_rect(0.0, 0.0, painter.width as f32, TAB_BAR_H, pal.tab_strip_bg);

    for &(idx, tr, cr) in &layout.tab_rects {
        let tab = &state.tabs[idx];
        let is_active = idx == state.active_tab;
        let hovered = tr.contains(mx, my);
        let bg = if is_active {
            pal.toolbar_bg
        } else if hovered {
            pal.tab_hover_bg
        } else {
            pal.tab_inactive_bg
        };
        painter.fill_rounded_rect(
            tr.x,
            tr.y,
            tr.width,
            tr.height + if is_active { 4.0 } else { 0.0 },
            [9.0, 9.0, 0.0, 0.0],
            bg,
        );
        if is_active {
            painter.fill_rounded_rect(tr.x + 10.0, tr.y, tr.width - 20.0, 2.5, [1.5; 4], pal.accent);
        }

        // Tab favicon or loading pulse dot
        if tab.is_loading() {
            let pulse = ((state.anim_phase * 5.0).sin() * 0.35 + 0.65).clamp(0.2, 1.0);
            let mut c = pal.accent;
            c[3] = (pulse * 255.0) as u8;
            painter.fill_rounded_rect(tr.x + 10.0, tr.y + 10.0, 11.0, 11.0, [5.5; 4], c);
        } else if let Some(fav) = &tab.favicon {
            painter.draw_image(tr.x + 8.0, tr.y + 8.0, 15.0, 15.0, [3.0; 4], fav, 1.0);
        } else {
            painter.stroke_svg_icon(
                "M 12 2 A 10 10 0 1 0 12 22 A 10 10 0 1 0 12 2 M 2 12 L 22 12",
                tr.x + 8.0,
                tr.y + 8.0,
                14.0,
                24.0,
                1.5,
                if is_active { pal.accent } else { pal.muted },
            );
        }

        // Tab Title clipped cleanly before close button
        painter.push_clip(tr.x + 27.0, tr.y, (tr.width - 54.0).max(10.0), tr.height);
        painter.draw_text(
            fonts,
            tr.x + 28.0,
            tr.y + 21.0,
            &crate::storage::links::text(&tab.title, 240),
            "Segoe UI",
            12.5,
            if is_active { 600 } else { 400 },
            false,
            0.0,
            if is_active { pal.text } else { pal.muted },
        );
        painter.pop_clip();

        // Tab Close `×` button
        if cr.contains(mx, my) {
            painter.fill_rounded_rect(cr.x, cr.y, cr.width, cr.height, [5.0; 4], pal.btn_hover);
        }
        painter.stroke_svg_icon(
            "M 7 7 L 17 17 M 17 7 L 7 17",
            cr.x + 3.0,
            cr.y + 3.0,
            12.0,
            24.0,
            1.6,
            pal.muted,
        );
    }

    // `+` New Tab button
    let ntb = layout.new_tab_btn;
    if ntb.contains(mx, my) {
        painter.fill_rounded_rect(ntb.x, ntb.y, ntb.width, ntb.height, [7.0; 4], pal.btn_hover);
    }
    painter.stroke_svg_icon(
        "M 12 5 L 12 19 M 5 12 L 19 12",
        ntb.x + 5.0,
        ntb.y + 5.0,
        16.0,
        24.0,
        1.8,
        pal.text,
    );

    // Native-style Windows 11 caption controls (`—`, `□`/`❐`, `✕`) integrated into the tab strip
    let min_b = layout.win_min_btn;
    if min_b.contains(mx, my) {
        painter.fill_rect(min_b.x, min_b.y, min_b.width, min_b.height, pal.btn_hover);
    }
    painter.fill_rect(
        min_b.x + (min_b.width - 10.0) * 0.5,
        min_b.y + min_b.height * 0.5,
        10.0,
        1.3,
        pal.text,
    );

    let max_b = layout.win_max_btn;
    if max_b.contains(mx, my) {
        painter.fill_rect(max_b.x, max_b.y, max_b.width, max_b.height, pal.btn_hover);
    }
    if state.is_maximized {
        // Restore (overlapping twin squares)
        let rx = max_b.x + (max_b.width - 10.0) * 0.5;
        let ry = max_b.y + (max_b.height - 10.0) * 0.5;
        painter.stroke_rounded_border(rx + 2.0, ry - 1.0, 8.5, 8.5, [0.0; 4], [1.2; 4], [pal.text; 4]);
        painter.fill_rect(rx - 0.5, ry + 1.5, 8.5, 8.5, if max_b.contains(mx, my) { pal.btn_hover } else { pal.tab_strip_bg });
        painter.stroke_rounded_border(rx - 0.5, ry + 1.5, 8.5, 8.5, [0.0; 4], [1.2; 4], [pal.text; 4]);
    } else {
        // Maximize (crisp 10x10 square)
        let rx = max_b.x + (max_b.width - 10.0) * 0.5;
        let ry = max_b.y + (max_b.height - 10.0) * 0.5;
        painter.stroke_rounded_border(rx, ry, 10.0, 10.0, [0.0; 4], [1.2; 4], [pal.text; 4]);
    }

    let cls_b = layout.win_close_btn;
    let cls_hover = cls_b.contains(mx, my);
    if cls_hover {
        painter.fill_rect(cls_b.x, cls_b.y, cls_b.width, cls_b.height, [232, 17, 35, 255]);
    }
    let cls_col = if cls_hover { [255, 255, 255, 255] } else { pal.text };
    painter.stroke_svg_icon(
        "M 6 6 L 18 18 M 18 6 L 6 18",
        cls_b.x + (cls_b.width - 12.0) * 0.5,
        cls_b.y + (cls_b.height - 12.0) * 0.5,
        12.0,
        24.0,
        1.5,
        cls_col,
    );

    // 2. Navigation Toolbar + Bookmarks Bar Background
    painter.fill_rect(
        0.0,
        TAB_BAR_H,
        painter.width as f32,
        layout.webpage_viewport.y - TAB_BAR_H,
        pal.toolbar_bg,
    );
    painter.fill_rect(0.0, layout.webpage_viewport.y - 1.0, painter.width as f32, 1.0, pal.border);

    draw_icon_btn(
        painter,
        layout.back_btn,
        "M 19 12 L 5 12 M 11 6 L 5 12 L 11 18",
        active.can_go_back(),
        false,
        mx,
        my,
        &pal,
    );
    draw_icon_btn(
        painter,
        layout.fwd_btn,
        "M 5 12 L 19 12 M 13 6 L 19 12 L 13 18",
        active.can_go_forward(),
        false,
        mx,
        my,
        &pal,
    );
    let reload_path = if active.is_loading() {
        "M 6 6 L 18 18 M 18 6 L 6 18"
    } else {
        "M 20 11 A 8 8 0 1 0 18 17 M 20 5 L 20 11 L 14 11"
    };
    draw_icon_btn(painter, layout.reload_btn, reload_path, true, false, mx, my, &pal);
    draw_icon_btn(
        painter,
        layout.home_btn,
        "M 3 11 L 12 3 L 21 11 M 6 10 L 6 20 L 18 20 L 18 10",
        true,
        false,
        mx,
        my,
        &pal,
    );

    // 3. Omnibox Address / Search Bar
    let ob = layout.omnibox_rect;
    let omni_focused = state.focus == ActiveFocus::Omnibox;
    painter.fill_rounded_rect(ob.x, ob.y, ob.width, ob.height, [9.0; 4], pal.omnibox_bg);
    painter.stroke_rounded_border(
        ob.x,
        ob.y,
        ob.width,
        ob.height,
        [9.0; 4],
        [if omni_focused { 1.8 } else { 1.0 }; 4],
        [if omni_focused {
            pal.omnibox_focus_border
        } else {
            pal.border
        }; 4],
    );

    // Security / Scheme icon inside left of Omnibox (clickable Site Info Popup button!)
    let lb = layout.lock_btn;
    if lb.contains(mx, my) || state.show_site_info {
        painter.fill_rounded_rect(lb.x, lb.y, lb.width, lb.height, [6.0; 4], pal.btn_hover);
    }
    let scheme = active.url.scheme.as_str();
    let connected = active.has_verified_connection()
        && (!omni_focused || state.omnibox.text == active.url.to_string());
    let badge_col = if connected {
        pal.ok_green
    } else if scheme == "about" {
        pal.accent
    } else {
        pal.muted
    };
    let badge_icon = if connected {
        "M 7 11 L 17 11 L 17 20 L 7 20 Z M 9 11 L 9 7 A 3 3 0 0 1 15 7 L 15 11"
    } else {
        "M 12 3 A 9 9 0 1 0 12 21 A 9 9 0 1 0 12 3 M 12 8 L 12 12 M 12 16 L 12.1 16"
    };
    painter.stroke_svg_icon(badge_icon, ob.x + 8.0, ob.y + 8.0, 16.0, 24.0, 1.7, badge_col);

    let text_rect = Rect {
        x: ob.x + 30.0,
        y: ob.y + 2.0,
        width: (ob.width - 64.0).max(20.0),
        height: ob.height - 4.0,
    };
    if !omni_focused && matches!(scheme, "https" | "http") {
        address::display(painter, fonts, text_rect, &active.url, &state.omnibox.text, &pal);
    } else {
        draw_text_input(
            painter, fonts, state.omnibox, text_rect, 13.5, omni_focused, state.caret_visible,
            "Введите адрес сайта или поисковый запрос...", &pal,
        );
    }

    // Bookmark Star `★` inside right of Omnibox
    let sb = layout.star_btn;
    let is_bm = state.storage.is_bookmarked(&active.url.to_string());
    if sb.contains(mx, my) {
        painter.fill_rounded_rect(sb.x, sb.y, sb.width, sb.height, [6.0; 4], pal.btn_hover);
    }
    painter.stroke_svg_icon(
        "M 12 3 L 14.9 8.9 L 21.4 9.8 L 16.7 14.4 L 17.8 20.9 L 12 17.8 L 6.2 20.9 L 7.3 14.4 L 2.6 9.8 L 9.1 8.9 Z",
        sb.x + 4.0,
        sb.y + 4.0,
        16.0,
        24.0,
        if is_bm { 2.2 } else { 1.5 },
        if is_bm { pal.star_gold } else { pal.muted },
    );

    // 4. Right Toolbar Controls (Zoom `- 100% +`, Find, Theme, DevTools)
    for (btn, label) in [
        (layout.zoom_out_btn, "−"),
        (
            layout.zoom_reset_btn,
            &format!("{}%", (active.zoom * 100.0).round() as i32),
        ),
        (layout.zoom_in_btn, "+"),
    ] {
        if btn.width <= 0. { continue; }
        let hov = btn.contains(mx, my);
        painter.fill_rounded_rect(
            btn.x,
            btn.y,
            btn.width,
            btn.height,
            [6.0; 4],
            if hov { pal.btn_hover } else { pal.omnibox_bg },
        );
        let tw = fonts.measure_text(label, "Segoe UI", 12.0, 600, false, 0.0);
        painter.draw_text(
            fonts,
            btn.x + (btn.width - tw) * 0.5,
            btn.y + 19.0,
            label,
            "Segoe UI",
            12.0,
            600,
            false,
            0.0,
            pal.text,
        );
    }

    draw_icon_btn(
        painter,
        layout.find_btn,
        "M 11 4 A 7 7 0 1 0 11 18 A 7 7 0 1 0 11 4 M 16 16 L 21 21",
        true,
        state.show_find,
        mx,
        my,
        &pal,
    );
    let theme_path = if dark {
        "M 12 7 A 5 5 0 1 0 12 17 A 5 5 0 1 0 12 7 M 12 2 L 12 4 M 12 20 L 12 22 M 2 12 L 4 12 M 20 12 L 22 12"
    } else {
        "M 18 15 A 7 7 0 0 1 9 6 A 7 7 0 1 0 18 15 Z"
    };
    draw_icon_btn(painter, layout.theme_btn, theme_path, true, false, mx, my, &pal);
    draw_icon_btn(
        painter,
        layout.devtools_btn,
        "M 8 7 L 3 12 L 8 17 M 16 7 L 21 12 L 16 17 M 14 5 L 10 19",
        true,
        state.show_devtools,
        mx,
        my,
        &pal,
    );

    let more = layout.menu_btn;
    let open = state.context_menu.is_some_and(|m| m.page.is_some());
    if open || more.contains(mx, my) {
        painter.fill_rounded_rect(more.x, more.y, more.width, more.height, [8.;4],
            if open { pal.selection_bg } else { pal.btn_hover });
    }
    for dy in [8., 14., 20.] {
        painter.fill_rounded_rect(more.x+14., more.y+dy, 4., 4., [2.;4],
            if open {pal.accent} else {pal.text});
    }

    // 5. Bookmarks Bar Chips
    for (chip_r, _) in &layout.bookmark_chips {
        if chip_r.contains(mx, my) {
            painter.fill_rounded_rect(
                chip_r.x,
                chip_r.y,
                chip_r.width,
                chip_r.height,
                [6.0; 4],
                pal.btn_hover,
            );
        }
    }
    for (idx, (chip_r, _)) in layout.bookmark_chips.iter().enumerate() {
        if let Some(label) = layout.bookmark_labels.get(idx) {
            painter.push_clip(chip_r.x + 6.0, chip_r.y, chip_r.width - 12.0, chip_r.height);
            painter.draw_text(
                fonts,
                chip_r.x + 10.0,
                chip_r.y + 16.5,
                label,
                "Segoe UI",
                12.5,
                500,
                false,
                0.0,
                pal.text,
            );
            painter.pop_clip();
        }
    }

    // 6. Animated Loading Progress Bar
    if active.is_loading() {
        let w = painter.width as f32;
        let bar_w = w * 0.28;
        let pos = ((state.anim_phase * 0.9).fract()) * (w + bar_w) - bar_w;
        painter.fill_rect(pos, layout.webpage_viewport.y - 2.5, bar_w, 2.5, pal.accent);
    }

    // 7. Custom Vertical Scrollbar
    let sb_track = layout.scrollbar_track;
    painter.fill_rect(
        sb_track.x,
        sb_track.y,
        sb_track.width,
        sb_track.height,
        pal.omnibox_bg,
    );
    if let Some(content_height) = active.page_height() {
        let total_h = (content_height * active.zoom).max(sb_track.height);
        if total_h > sb_track.height + 1.0 {
            let ratio = sb_track.height / total_h;
            let thumb_h = (sb_track.height * ratio).clamp(28.0, sb_track.height);
            let max_scroll = (total_h - sb_track.height).max(1.0);
            let scroll_frac = (active.scroll_y / max_scroll).clamp(0.0, 1.0);
            let thumb_y = sb_track.y + scroll_frac * (sb_track.height - thumb_h);
            let thumb_rect = Rect {
                x: sb_track.x + 2.0,
                y: thumb_y,
                width: sb_track.width - 4.0,
                height: thumb_h,
            };
            layout.scrollbar_thumb = thumb_rect;
            let hov = thumb_rect.contains(mx, my);
            painter.fill_rounded_rect(
                thumb_rect.x,
                thumb_rect.y,
                thumb_rect.width,
                thumb_rect.height,
                [4.0; 4],
                if hov { pal.accent } else { pal.muted },
            );
        }
    }

    // 8. Docked DevTools Inspector Panel (`F12`)
    if state.show_devtools && layout.devtools_rect.width > 0.0 {
        paint_devtools_panel(painter, fonts, layout, active, &state, &pal);
    }

    // 9. Floating Find-in-Page Bar (`Ctrl+F`)
    if state.show_find {
        let fb = layout.find_box_rect;
        painter.draw_box_shadow(fb.x, fb.y, fb.width, fb.height, [10.0; 4], 0.0, 4.0, 12.0, 0.0, [0, 0, 0, 90]);
        painter.fill_rounded_rect(fb.x, fb.y, fb.width, fb.height, [10.0; 4], pal.toolbar_bg);
        painter.stroke_rounded_border(
            fb.x,
            fb.y,
            fb.width,
            fb.height,
            [10.0; 4],
            [1.2; 4],
            [pal.border; 4],
        );

        draw_text_input(
            painter,
            fonts,
            state.find_input,
            Rect {
                x: fb.x + 10.0,
                y: fb.y + 4.0,
                width: fb.width - 155.0,
                height: fb.height - 8.0,
            },
            13.0,
            state.focus == ActiveFocus::FindBar,
            state.caret_visible,
            "Поиск на странице...",
            &pal,
        );

        let count_str = if active.find_count() == 0 {
            String::from("0 / 0")
        } else {
            format!(
                "{} / {}",
                active.active_match.unwrap_or(0) + 1,
                active.find_count()
            )
        };
        painter.draw_text(
            fonts,
            fb.x + fb.width - 138.0,
            fb.y + 22.0,
            &count_str,
            "Segoe UI",
            11.5,
            500,
            false,
            0.0,
            pal.muted,
        );

        draw_icon_btn(
            painter,
            layout.find_prev_btn,
            "M 6 15 L 12 9 L 18 15",
            true,
            false,
            mx,
            my,
            &pal,
        );
        draw_icon_btn(
            painter,
            layout.find_next_btn,
            "M 6 9 L 12 15 L 18 9",
            true,
            false,
            mx,
            my,
            &pal,
        );
        draw_icon_btn(
            painter,
            layout.find_close_btn,
            "M 7 7 L 17 17 M 17 7 L 7 17",
            true,
            false,
            mx,
            my,
            &pal,
        );
    }

    // 10. Floating Hovered Link Preview Pill (bottom-left)
    if let Some(raw) = &active.hovered_link {
        let preview = address::preview(raw, fonts, (layout.webpage_viewport.width - 32.).max(1.));
        let link = preview.as_str();
        let tw = fonts
            .measure_text(link, "Segoe UI", 12.0, 400, false, 0.0)
            .min(layout.webpage_viewport.width - 32.0);
        let pw = tw + 20.0;
        let py = painter.height as f32 - 28.0;
        painter.fill_rounded_rect(6.0, py, pw, 22.0, [6.0; 4], pal.toolbar_bg);
        painter.stroke_rounded_border(6.0, py, pw, 22.0, [6.0; 4], [1.0; 4], [pal.border; 4]);
        painter.push_clip(12.0, py, pw - 12.0, 22.0);
        painter.draw_text(
            fonts,
            14.0,
            py + 15.0,
            link,
            "Segoe UI",
            12.0,
            400,
            false,
            0.0,
            pal.muted,
        );
        painter.pop_clip();
    }

    // 11. Floating Omnibox Autocomplete Dropdown
    if omni_focused && !layout.suggestion_rows.is_empty() {
        let first_r = layout.suggestion_rows[0].0;
        let total_h = (layout.suggestion_rows.len() as f32) * 32.0;
        painter.draw_box_shadow(
            first_r.x,
            first_r.y,
            first_r.width,
            total_h,
            [10.0; 4],
            0.0,
            8.0,
            20.0,
            0.0,
            [0, 0, 0, 110],
        );
        painter.fill_rounded_rect(
            first_r.x,
            first_r.y,
            first_r.width,
            total_h,
            [10.0; 4],
            pal.toolbar_bg,
        );
        painter.stroke_rounded_border(
            first_r.x,
            first_r.y,
            first_r.width,
            total_h,
            [10.0; 4],
            [1.0; 4],
            [pal.border; 4],
        );

        for (i, (row_r, _)) in layout.suggestion_rows.iter().enumerate() {
            let selected = state.selected_suggestion == Some(i) || row_r.contains(mx, my);
            if selected {
                painter.fill_rounded_rect(
                    row_r.x + 3.0,
                    row_r.y + 2.0,
                    row_r.width - 6.0,
                    row_r.height - 4.0,
                    [6.0; 4],
                    pal.btn_hover,
                );
            }
            if let Some((title, url)) = state.suggestions.get(i) {
                let room = (row_r.width - 24.).max(0.);
                let caption = fonts.measure_text(title,"Segoe UI",12.5,600,false,0.).min(room * 0.42);
                let preview = address::preview(url, fonts, (room - caption - 10.).max(1.));
                painter.push_clip(row_r.x + 12., row_r.y, caption, row_r.height);
                painter.draw_text(
                    fonts, row_r.x + 12., row_r.y + 20.5, title,
                    "Segoe UI", 12.5, 600, false, 0., pal.text,
                );
                painter.pop_clip();
                painter.push_clip(row_r.x + 22. + caption, row_r.y, (room - caption - 10.).max(1.), row_r.height);
                painter.draw_text(
                    fonts, row_r.x + 22. + caption, row_r.y + 20.5, &preview,
                    "Segoe UI", 12., 400, false, 0., pal.muted,
                );
                painter.pop_clip();
            }
        }
    }

    // 12. Floating Site Security, Cookie & HTTP Cache Popup (Lock Icon Click)
    if state.show_site_info && let Some(panel)=state.panel {
        site_info::paint(painter,fonts,layout,&state,panel,&pal);
    }

    if let Some(cm) = state.context_menu {
        menu::paint(painter, fonts, cm, layout, &pal, (mx, my));
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_icon_btn(
    painter: &mut Painter,
    r: Rect,
    svg_d: &str,
    enabled: bool,
    toggled: bool,
    mx: f32,
    my: f32,
    pal: &UiPalette,
) {
    if r.width <= 0. || r.height <= 0. {
        return;
    }
    if toggled {
        painter.fill_rounded_rect(r.x, r.y, r.width, r.height, [8.0; 4], pal.selection_bg);
    } else if enabled && r.contains(mx, my) {
        painter.fill_rounded_rect(r.x, r.y, r.width, r.height, [8.0; 4], pal.btn_hover);
    }
    let mut col = if toggled {
        pal.accent
    } else if enabled {
        pal.text
    } else {
        pal.muted
    };
    if !enabled {
        col[3] = 100;
    }
    let icon_s = (r.width - 14.0).clamp(12.0, 18.0);
    painter.stroke_svg_icon(
        svg_d,
        r.x + (r.width - icon_s) * 0.5,
        r.y + (r.height - icon_s) * 0.5,
        icon_s,
        24.0,
        1.75,
        col,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_text_input(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    input: &TextInput,
    rect: Rect,
    font_size: f32,
    focused: bool,
    caret_visible: bool,
    placeholder: &str,
    pal: &UiPalette,
) {
    painter.push_clip(rect.x, rect.y, rect.width, rect.height);
    let (asc, _) = fonts.font_vertical_metrics("Segoe UI", font_size, 400, false);
    let base_y = rect.y + ((rect.height - font_size) * 0.5).max(0.0) + asc;

    let positions = if focused {
        fonts.char_x_positions(&input.text, "Segoe UI", font_size, 400, false, 0.0)
    } else {
        Vec::new()
    };
    let caret_px = positions.get(input.cursor).copied().unwrap_or(0.0);
    let show_start = input.anchor == 0 && input.cursor + 1 == positions.len();
    let scroll_x = if !focused || show_start {
        0.
    } else {
        let visible = (rect.width - 4.).max(1.);
        let max_offset = (positions.last().copied().unwrap_or_default() - visible).max(0.);
        input.viewport_x.get().max(caret_px-visible).min(caret_px).clamp(0.,max_offset)
    };
    input.viewport_x.set(scroll_x);

    if focused
        && let Some((s, e)) = input.selection_range()
    {
        let sx0 = rect.x + positions.get(s).copied().unwrap_or(0.0) - scroll_x;
        let sx1 = rect.x + positions.get(e).copied().unwrap_or(0.0) - scroll_x;
        painter.fill_rounded_rect(
            sx0,
            rect.y + 3.0,
            (sx1 - sx0).max(2.0),
            rect.height - 6.0,
            [3.0; 4],
            pal.selection_bg,
        );
    }

    if input.text.is_empty() && !focused {
        painter.draw_text(
            fonts,
            rect.x,
            base_y,
            placeholder,
            "Segoe UI",
            font_size,
            400,
            false,
            0.0,
            pal.muted,
        );
    } else {
        painter.draw_text(
            fonts,
            rect.x - scroll_x,
            base_y,
            if !focused && input.text.len()>4096 {
                &input.text[..input.text.floor_char_boundary(4096)]
            } else { &input.text },
            "Segoe UI",
            font_size,
            400,
            false,
            0.0,
            pal.text,
        );
    }

    if focused && caret_visible {
        let cx = rect.x + caret_px - scroll_x;
        painter.fill_rect(
            cx,
            rect.y + (rect.height - font_size) * 0.5,
            1.6,
            font_size + 2.0,
            pal.accent,
        );
    }

    painter.pop_clip();
}

fn paint_devtools_panel(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    layout: &ChromeLayout,
    tab: &Tab,
    state: &ChromeRenderState<'_>,
    pal: &UiPalette,
) {
    let dr = layout.devtools_rect;
    painter.fill_rect(dr.x, dr.y, dr.width, dr.height, pal.toolbar_bg);
    painter.fill_rect(dr.x, dr.y, 1.0, dr.height, pal.border);

    let tabs = [
        (DevToolsTab::Elements, "Elements"),
        (DevToolsTab::Console, "Console"),
        (DevToolsTab::Network, "Network"),
    ];
    for (i, (kind, label)) in tabs.iter().enumerate() {
        let br = layout.devtools_tab_btns[i];
        let active = state.devtools_tab == *kind;
        painter.fill_rounded_rect(
            br.x,
            br.y,
            br.width,
            br.height,
            [6.0; 4],
            if active { pal.accent } else { pal.omnibox_bg },
        );
        let tw = fonts.measure_text(label, "Segoe UI", 12.0, 600, false, 0.0);
        painter.draw_text(
            fonts,
            br.x + (br.width - tw) * 0.5,
            br.y + 17.5,
            label,
            "Segoe UI",
            12.0,
            600,
            false,
            0.0,
            if active { [255, 255, 255, 255] } else { pal.text },
        );
    }

    let body_y = dr.y + 38.0;
    let body_h = (dr.height - 44.0).max(40.0);
    painter.push_clip(dr.x + 8.0, body_y, dr.width - 16.0, body_h);

    let info = tab.inspector(state.devtools_tab);
    match state.devtools_tab {
        DevToolsTab::Elements => {
            let mut y = body_y + 14.0;
            for (depth, element, text) in &info.rows {
                if y > body_y + body_h - 110.0 {break;}
                let (size,weight,color) = if *element {(11.5,600,pal.accent)} else {(11.,400,pal.muted)};
                painter.draw_text(
                    fonts, dr.x + 10. + *depth as f32 * 12., y, text,
                    "Consolas", size, weight, false, 0., color,
                );
                y += if *element {15.5} else {15.};
            }
            if let Some(tag) = &info.node {
                let inspect_y = dr.y + dr.height - 108.0;
                painter.fill_rect(dr.x + 8., inspect_y, dr.width - 16., 1., pal.border);
                painter.draw_text(
                    fonts, dr.x + 10., inspect_y + 18., &format!("Computed CSS: {tag}"),
                    "Consolas", 12., 700, false, 0., pal.accent,
                );
                for (i, line) in info.computed.iter().enumerate() {
                    painter.draw_text(
                        fonts, dr.x + 10., inspect_y + 36. + i as f32 * 16.5, line,
                        "Consolas", 11.5, 400, false, 0., pal.muted,
                    );
                }
            }
        }
        DevToolsTab::Console => {
            let log_area_bottom = layout.devtools_repl_rect.y - 8.0;
            let mut y = body_y + 14.0;
            if !info.console.is_empty() {
                let max_rows = ((log_area_bottom - body_y) / 17.0).floor().max(1.0) as usize;
                let skip = info.console.len().saturating_sub(max_rows);
                for entry in info.console.iter().skip(skip) {
                    let col = match entry.level {
                        LogLevel::Error => [239, 68, 68, 255],
                        LogLevel::Warn => [245, 158, 11, 255],
                        LogLevel::Info => pal.accent,
                        LogLevel::Log => pal.text,
                    };
                    painter.draw_text(
                        fonts,
                        dr.x + 10.0,
                        y,
                        &entry.text,
                        "Consolas",
                        12.0,
                        400,
                        false,
                        0.0,
                        col,
                    );
                    y += 17.0;
                }
            }
            painter.pop_clip();

            // Interactive JS REPL Input Box at bottom of Console
            let rr = layout.devtools_repl_rect;
            let repl_focused = state.focus == ActiveFocus::ConsoleRepl;
            painter.fill_rounded_rect(rr.x, rr.y, rr.width, rr.height, [6.0; 4], pal.omnibox_bg);
            painter.stroke_rounded_border(
                rr.x,
                rr.y,
                rr.width,
                rr.height,
                [6.0; 4],
                [if repl_focused { 1.5 } else { 1.0 }; 4],
                [if repl_focused { pal.accent } else { pal.border }; 4],
            );
            painter.draw_text(
                fonts,
                rr.x + 7.0,
                rr.y + 19.0,
                ">",
                "Consolas",
                13.0,
                700,
                false,
                0.0,
                pal.accent,
            );
            draw_text_input(
                painter,
                fonts,
                state.repl_input,
                Rect {
                    x: rr.x + 20.0,
                    y: rr.y + 2.0,
                    width: rr.width - 26.0,
                    height: rr.height - 4.0,
                },
                12.5,
                repl_focused,
                state.caret_visible,
                "Выполнить JavaScript (Enter)...",
                pal,
            );
            return;
        }
        DevToolsTab::Network => {
            let mut y = body_y + 14.0;
            for entry in info.network.iter().rev().take(28) {
                let status_col = if entry.status == 0 || entry.status >= 400 {
                    [239, 68, 68, 255]
                } else {
                    pal.ok_green
                };
                let status_str = if entry.status == 0 {
                    String::from("ERR")
                } else if entry.from_cache {
                    format!("{}*", entry.status)
                } else {
                    format!("{}", entry.status)
                };
                painter.draw_text(
                    fonts,
                    dr.x + 10.0,
                    y,
                    &status_str,
                    "Consolas",
                    11.5,
                    700,
                    false,
                    0.0,
                    status_col,
                );
                let char_count = entry.url.chars().count();
                let short_url = if char_count > 34 {
                    let tail: String = entry.url.chars().skip(char_count - 31).collect();
                    format!("...{tail}")
                } else {
                    entry.url.clone()
                };
                let timing = if entry.from_cache {
                    String::from("cache")
                } else {
                    format!("{}ms", entry.duration_ms)
                };
                painter.draw_text(
                    fonts,
                    dr.x + 48.0,
                    y,
                    &format!(
                        "{} ({:.1} KB, {timing})",
                        short_url,
                        entry.size_bytes as f32 / 1024.0,
                    ),
                    "Consolas",
                    11.0,
                    400,
                    false,
                    0.0,
                    pal.text,
                );
                y += 18.0;
            }
        }
    }

    painter.pop_clip();
}
