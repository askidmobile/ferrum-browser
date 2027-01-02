//! Custom-designed, vector-rendered Browser UI Chrome for Ferrum Browser:
//! - Multi-tab strip with favicons, active elevation, close & new-tab buttons
//! - Navigation toolbar (Back, Forward, Reload/Stop, Home)
//! - Interactive Omnibox (HTTPS lock badge, full Unicode selection/clipboard, Bookmark star, Autocomplete dropdown)
//! - Quick Bookmarks Bar & Animated Loading Progress Bar
//! - Custom draggable Vertical Scrollbar, Floating Find-in-Page Bar (`Ctrl+F`), Hovered Link Pill
//! - Docked DevTools Inspector (`F12`: Live DOM Elements + Computed CSS, Interactive JS Console REPL, Network Monitor)

pub mod a11y_panel;
pub(crate) mod address;
pub mod application;
pub mod console;
mod menu;
mod motion;
pub mod network;
mod paint;
pub mod perf;
pub mod sources;
pub use menu::{BrowserCommand, MenuPage};
pub use paint::{
    is_hovering_top_tooltip_control, paint_browser_chrome, paint_hovered_link_pill, paint_scrollbar,
};
pub use motion::has_active_ui_animation;
pub(crate) mod site_info;
use crate::assets::FONT_UI;
use crate::storage::BrowserStorage;
use crate::tab::Tab;
use ferrum_html::NodeId;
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
pub(crate) const ADDRESS_FONT_SIZE: f32 = 14.0;

pub(crate) fn scrollbar_gutter(url: &ferrum_net::Url) -> f32 {
    if url.scheme == "about" && url.opaque.as_deref() == Some("home") {
        0.0
    } else {
        SCROLLBAR_W
    }
}

fn text_baseline(fonts: &mut FontSystem, rect: Rect, size: f32) -> f32 {
    let (asc, desc) = fonts.font_vertical_metrics(FONT_UI, size, 400, false);
    (rect.y + (rect.height + asc + desc) * 0.5).round()
}
pub const DEVTOOLS_W: f32 = 420.0;
pub const VERTICAL_TAB_SIDEBAR_W: f32 = 220.0;

// Метрики гайда (docs/design/guide.md): панель 44 px, кнопка 32×32,
// адресная строка 32 px radius 8 px, фокус 2 px, закладки 30 px.
pub const OMNIBOX_H: f32 = 32.0;
pub const OMNIBOX_RADIUS: f32 = 8.0;
pub const OMNIBOX_FOCUS_WIDTH: f32 = 2.0;
pub const NAV_BTN_SIZE: f32 = 32.0;
pub const NAV_ICON_SIZE: f32 = 18.0;
pub const SUGGESTION_ROW_H: f32 = 44.0;
pub const TAB_RADIUS: f32 = 8.0;
pub const TAB_SKEW: f32 = 10.0;
pub const TAB_ACTIVE_LINE_W: f32 = 60.0;
pub const TAB_ACTIVE_LINE_H: f32 = 2.0;
pub const HOVER_MS: u64 = motion::HOVER_MS;
pub const TOOLTIP_DELAY_MS: u64 = motion::TOOLTIP_DELAY_MS;
pub const PRIMARY_BUTTON_BG: [u8; 4] = [222, 16, 62, 255];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveFocus {
    Page,
    Omnibox,
    FindBar,
    ConsoleRepl,
    ConsoleOutput,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevToolsTab {
    Elements,
    Console,
    Network,
    Performance,
    Sources,
    Application,
    Accessibility,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    // Роли палитры «Железо и рубин» из гайда.
    pub page_bg: [u8; 4],
    pub panel_bg: [u8; 4],
    pub link: [u8; 4],
    pub active_line: [u8; 4],
    pub primary: [u8; 4],
    pub on_primary: [u8; 4],
    pub row_line: [u8; 4],
    pub icon_box_bg: [u8; 4],
    pub warning: [u8; 4],
    pub danger: [u8; 4],
    pub tooltip_bg: [u8; 4],
    pub tooltip_text: [u8; 4],
}

impl UiPalette {
    pub fn for_theme(dark: bool) -> Self {
        if dark {
            Self {
                tab_strip_bg: [16, 17, 20, 255],   // #101114
                tab_inactive_bg: [16, 17, 20, 255],
                tab_hover_bg: [43, 47, 54, 255],   // #2B2F36
                toolbar_bg: [29, 31, 36, 255],     // #1D1F24
                omnibox_bg: [16, 17, 20, 255],
                omnibox_focus_border: [255, 82, 111, 255], // #FF526F
                border: [65, 68, 77, 255],         // #41444D
                text: [245, 246, 248, 255],        // #F5F6F8
                muted: [174, 179, 189, 255],       // #AEB3BD
                btn_hover: [43, 47, 54, 255],
                accent: [222, 16, 62, 255],        // #DE103E
                selection_bg: [98, 11, 32, 255],   // #620B20
                ok_green: [63, 185, 128, 255],
                star_gold: [222, 16, 62, 255],
                page_bg: [16, 17, 20, 255],
                panel_bg: [29, 31, 36, 255],
                link: [255, 120, 144, 255],        // #FF7890
                active_line: [255, 82, 111, 255],  // #FF526F
                primary: [222, 16, 62, 255],
                on_primary: [255, 255, 255, 255],
                row_line: [47, 49, 57, 255],
                icon_box_bg: [16, 17, 20, 255],
                warning: [255, 170, 90, 255],
                danger: [255, 110, 120, 255],
                tooltip_bg: [43, 47, 54, 255],
                tooltip_text: [245, 246, 248, 255],
            }
        } else {
            Self {
                tab_strip_bg: [241, 242, 245, 255], // #F1F2F5
                tab_inactive_bg: [241, 242, 245, 255],
                tab_hover_bg: [229, 231, 236, 255], // #E5E7EC
                toolbar_bg: [255, 255, 255, 255],   // #FFFFFF
                omnibox_bg: [241, 242, 245, 255],
                omnibox_focus_border: [173, 13, 52, 255], // #AD0D34
                border: [204, 208, 216, 255],       // #CCD0D8
                text: [32, 34, 39, 255],            // #202227
                muted: [86, 93, 104, 255],          // #565D68
                btn_hover: [229, 231, 236, 255],
                accent: [222, 16, 62, 255],         // #DE103E
                selection_bg: [250, 219, 225, 255], // #FADBE1
                ok_green: [22, 128, 87, 255],
                star_gold: [222, 16, 62, 255],
                page_bg: [241, 242, 245, 255],
                panel_bg: [255, 255, 255, 255],
                link: [173, 13, 52, 255],           // #AD0D34
                active_line: [173, 13, 52, 255],    // #AD0D34
                primary: [222, 16, 62, 255],
                on_primary: [255, 255, 255, 255],
                row_line: [229, 231, 236, 255],
                icon_box_bg: [241, 242, 245, 255],
                warning: [180, 95, 10, 255],
                danger: [196, 34, 42, 255],
                tooltip_bg: [32, 34, 39, 255],
                tooltip_text: [255, 255, 255, 255],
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
    ConsoleCopySelection,
    ConsoleCopyAll,
    ConsoleSelectAll,
    ConsoleClear,
    ViewSource,
    InspectElement(Option<NodeId>),
    SpellReplace {
        node: NodeId,
        start: usize,
        end: usize,
        replacement: String,
    },
    SpellAddWord(String),
    TabPin(usize),
    TabMute(usize),
    TabDuplicate(usize),
    TabNewGroup(usize),
    TabRemoveFromGroup(usize),
    TabClose(usize),
    TabCloseOthers(usize),
}

#[derive(Debug, Clone)]
pub struct ContextMenu {
    pub x: f32,
    pub y: f32,
    pub items: Vec<(String, ContextMenuAction)>,
    pub page: Option<MenuPage>,
    pub selected: Option<usize>,
    pub(crate) hints: Vec<(String, bool)>,
    pub(crate) scroll: usize,
}

/// Interactive hit-regions computed each frame for crisp 1:1 UI clicking & hover highlights.
#[derive(Default)]
pub struct ChromeLayout {
    pub tab_rects: Vec<(usize, Rect, Rect)>, // (real_tab_idx, tab_rect, close_btn_rect)
    pub tab_group_pills: Vec<(u64, Rect)>,
    pub new_tab_btn: Rect,
    pub profile_btn: Rect,
    pub incognito_badge: Rect,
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
    pub(crate) context_menu_indices: Vec<usize>,
    pub find_box_rect: Rect,
    pub find_prev_btn: Rect,
    pub find_next_btn: Rect,
    pub find_close_btn: Rect,
    pub scrollbar_track: Rect,
    pub scrollbar_thumb: Rect,
    pub devtools_rect: Rect,
    pub devtools_tab_btns: [Rect; 7],
    pub devtools_telemetry_strip: Rect,
    pub devtools_console_toolbar: Rect,
    pub devtools_console_copy_btn: Rect,
    pub devtools_console_copy_all_btn: Rect,
    pub devtools_console_clear_btn: Rect,
    pub devtools_console_rect: Rect,
    pub devtools_console_scrollbar_track: Rect,
    pub devtools_console_scrollbar_thumb: Rect,
    pub devtools_repl_rect: Rect,
    pub devtools_network_hits: network::NetworkHitRects,
    pub devtools_perf_hits: perf::PerfHitRects,
    pub devtools_sources_hits: sources::SourcesHitRects,
    pub devtools_app_hits: application::AppHitRects,
    pub devtools_a11y_hits: a11y_panel::A11yHitRects,
    pub vertical_tabs: bool,
    pub vertical_sidebar_rect: Rect,
    pub autofill_bar_rect: Rect,
    pub autofill_accept_btn: Rect,
    pub autofill_dismiss_btn: Rect,
    pub webpage_viewport: Rect,
}

impl ChromeLayout {
    // Let the start page backdrop reach both edges. In a short window the
    // scrollbar overlays it, so showing a thumb never changes line wrapping.
    pub(crate) fn for_page(mut self, tab: &Tab) -> Self {
        if scrollbar_gutter(&tab.url) == 0.0 {
            self.webpage_viewport.width += self.scrollbar_track.width;
            if tab.page_height().is_none_or(|h| h * tab.zoom <= self.webpage_viewport.height + 1.) {
                self.scrollbar_track = Rect::default();
            }
        }
        let sb_track = self.scrollbar_track;
        if sb_track.width > 0.0
            && let Some(content_height) = tab.page_height()
        {
            let total_h = (content_height * tab.zoom).max(sb_track.height);
            if total_h > sb_track.height + 1.0 {
                let ratio = sb_track.height / total_h;
                let thumb_h = (sb_track.height * ratio).clamp(28.0, sb_track.height);
                let max_scroll = (total_h - sb_track.height).max(1.0);
                let scroll_frac = (tab.scroll_y / max_scroll).clamp(0.0, 1.0);
                let thumb_y = sb_track.y + scroll_frac * (sb_track.height - thumb_h);
                self.scrollbar_thumb = Rect {
                    x: sb_track.x + 2.0,
                    y: thumb_y,
                    width: sb_track.width - 4.0,
                    height: thumb_h,
                };
            }
        }
        self
    }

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
                y: 5.0,
                width: tab_w - 4.0,
                height: TAB_BAR_H - 5.0,
            };
            let cr = Rect {
                x: tr.x + tr.width - 26.0,
                y: tr.y + 7.0,
                width: 20.0,
                height: 20.0,
            };
            cl.tab_rects.push((real_idx, tr, cr));
            tx += tab_w;
        }
        cl.new_tab_btn = Rect {
            x: tx + 2.0,
            y: 5.0,
            width: 28.0,
            height: 28.0,
        };
        cl.caption_drag_x0 = cl.new_tab_btn.x + cl.new_tab_btn.width + 4.0;
        cl.caption_drag_x1 = win_ctrl_x;

        // 2. Navigation Toolbar (`38..82`), кнопки 32×32 и адрес 32 px.
        let ty = TAB_BAR_H + 6.0;
        let btn = NAV_BTN_SIZE;
        cl.back_btn = Rect { x: 10.0, y: ty, width: btn, height: btn };
        cl.fwd_btn = Rect { x: 46.0, y: ty, width: btn, height: btn };
        cl.reload_btn = Rect { x: 82.0, y: ty, width: btn, height: btn };
        let mut omni_x = 122.;
        if win_w >= 460. {
            cl.home_btn = Rect { x: 118.0, y: ty, width: btn, height: btn };
            omni_x = 158.;
        }
        // Reserve the menu first. Compact windows can still reach actions
        // that no longer fit alongside a readable address field.
        let mut right = win_w - 8.;
        let mut icon = || {
            let r = Rect {x: right - btn, y: ty, width: btn, height: btn};
            right -= btn + 4.;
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
            height: OMNIBOX_H,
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
            menu::layout(&mut cl, cm, win_w, win_h, fonts);
        }

        // 3. Bookmarks Bar (`82..112`)
        let by = TAB_BAR_H + TOOLBAR_H + 3.0;
        let mut bx = 12.0f32;
        for b in if show_bookmarks { bookmarks } else { &[] } {
            let Some(url) = crate::storage::links::native_destination(&b.url) else { continue; };
            let title = crate::storage::links::text(&b.title, 128);
            let tw = fonts.measure_text(&title, FONT_UI, 13.0, 500, false, 0.0);
            let chip_w = (tw + 38.0).min(200.0);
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
            bx += chip_w + 4.0;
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
            let tab_btn_w = (dt_w - 16.0) / 7.0;
            for i in 0..7 {
                cl.devtools_tab_btns[i] = Rect {
                    x: dx + 8.0 + (i as f32) * tab_btn_w,
                    y: content_y + 6.0,
                    width: (tab_btn_w - 2.0).max(16.0),
                    height: 26.0,
                };
            }
            cl.devtools_telemetry_strip = Rect {
                x: dx + 8.0,
                y: content_y + 36.0,
                width: (dt_w - 16.0).max(16.0),
                height: perf::TELEMETRY_STRIP_H,
            };
            cl.devtools_repl_rect = Rect {
                x: dx + 8.0,
                y: content_y + content_h - 36.0,
                width: dt_w - 16.0,
                height: 28.0,
            };
            cl.devtools_console_toolbar = Rect {
                x: dx + 8.0,
                y: content_y + 62.0,
                width: (dt_w - 16.0).max(16.0),
                height: console::TOOLBAR_H,
            };
            let console_y = cl.devtools_console_toolbar.bottom() + console::TOOLBAR_GAP;
            let console_h = (cl.devtools_repl_rect.y - 8.0 - console_y).max(0.0);
            cl.devtools_console_rect = Rect {
                x: dx + 8.0,
                y: console_y,
                width: (dt_w - 16.0).max(16.0),
                height: console_h,
            };
            cl.devtools_console_scrollbar_track = Rect {
                x: cl.devtools_console_rect.right() - console::SCROLLBAR_W,
                y: console_y + 1.0,
                width: console::SCROLLBAR_W - 1.0,
                height: (console_h - 2.0).max(0.0),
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
        let bar_w = 340.0_f32.min((page_area_w - 24.0).max(160.0));
        cl.autofill_bar_rect = Rect {
            x: (page_area_w - bar_w - 16.0).max(8.0),
            y: content_y + 8.0,
            width: bar_w,
            height: 44.0,
        };
        cl.autofill_accept_btn = Rect {
            x: cl.autofill_bar_rect.right() - 132.0,
            y: cl.autofill_bar_rect.y + 9.0,
            width: 62.0,
            height: 26.0,
        };
        cl.autofill_dismiss_btn = Rect {
            x: cl.autofill_bar_rect.right() - 64.0,
            y: cl.autofill_bar_rect.y + 9.0,
            width: 54.0,
            height: 26.0,
        };

        // 5. Floating Omnibox Autocomplete Suggestions
        for (i, (_, url)) in suggestions.iter().take(6).enumerate() {
            cl.suggestion_rows.push((
                Rect {
                    x: cl.omnibox_rect.x,
                    y: cl.omnibox_rect.y + cl.omnibox_rect.height + 4.0
                        + (i as f32) * SUGGESTION_ROW_H,
                    width: cl.omnibox_rect.width,
                    height: SUGGESTION_ROW_H,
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

    /// Refines the tab strip hit regions with pinned compact chips, collapsible
    /// named/colored tab groups, a profile switcher chip, and an incognito badge.
    /// Rearranges tabs into a left vertical sidebar when `Settings.vertical_tabs`
    /// is enabled and the window is wide enough (`>= 640px`).
    pub fn apply_vertical_tabs(
        &mut self,
        win_w: f32,
        win_h: f32,
        show_bookmarks: bool,
        tabs: &[Tab],
        groups: &[crate::tabs_meta::TabGroup],
    ) {
        if win_w < 640.0 {
            self.vertical_tabs = false;
            self.vertical_sidebar_rect = Rect::default();
            return;
        }
        let content_y = top_height(show_bookmarks);
        let content_h = (win_h - content_y).max(60.0);
        let side_w = VERTICAL_TAB_SIDEBAR_W.min(win_w * 0.3);
        self.vertical_tabs = true;
        self.vertical_sidebar_rect = Rect {
            x: 0.0,
            y: content_y,
            width: side_w,
            height: content_h,
        };
        self.tab_rects.clear();
        self.tab_group_pills.clear();
        let mut y = content_y + 8.0;
        let row_h = 30.0;
        let mut seen_groups = std::collections::HashSet::new();
        for (idx, tab) in tabs.iter().enumerate() {
            if let Some(gid) = tab.group_id
                && let Some(group) = groups.iter().find(|g| g.id == gid)
            {
                if seen_groups.insert(gid) {
                    self.tab_group_pills.push((
                        gid,
                        Rect {
                            x: 8.0,
                            y,
                            width: side_w - 16.0,
                            height: 22.0,
                        },
                    ));
                    y += 26.0;
                }
                if group.collapsed {
                    continue;
                }
            }
            if y + row_h > win_h - 40.0 {
                break;
            }
            let tr = Rect {
                x: 6.0,
                y,
                width: side_w - 12.0,
                height: row_h,
            };
            let cr = Rect {
                x: tr.x + tr.width - 24.0,
                y: tr.y + 5.0,
                width: 20.0,
                height: 20.0,
            };
            self.tab_rects.push((idx, tr, cr));
            y += row_h + 3.0;
        }
        self.new_tab_btn = Rect {
            x: 8.0,
            y: (win_h - 34.0).max(y),
            width: 28.0,
            height: 28.0,
        };
        self.webpage_viewport.x = side_w;
        self.webpage_viewport.width = (self.webpage_viewport.width - side_w).max(80.0);
    }

    pub fn apply_tab_extras(
        &mut self,
        tabs: &[Tab],
        active_tab: usize,
        groups: &[crate::tabs_meta::TabGroup],
        incognito: bool,
        fonts: &mut FontSystem,
    ) {
        self.tab_group_pills.clear();
        let win_ctrl_x = self.win_min_btn.x;
        let btn_size = 26.0f32;
        self.profile_btn = Rect {
            x: (win_ctrl_x - btn_size - 8.0).max(0.0),
            y: 6.0,
            width: btn_size,
            height: btn_size,
        };
        let mut right_edge = self.profile_btn.x - 6.0;
        if incognito {
            let label = "Incognito";
            let w = fonts.measure_text(label, FONT_UI, 11.5, 600, false, 0.0) + 18.0;
            self.incognito_badge = Rect {
                x: (right_edge - w).max(0.0),
                y: 8.0,
                width: w,
                height: 22.0,
            };
            right_edge = self.incognito_badge.x - 6.0;
        } else {
            self.incognito_badge = Rect::default();
        }

        // Rebuild tab rects only if we actually have pinned tabs, groups, or incognito badge.
        let has_special = incognito || !groups.is_empty() || tabs.iter().any(|t| t.pinned);
        if !has_special {
            self.caption_drag_x1 = self.profile_btn.x - 4.0;
            return;
        }

        let area_end = (right_edge - 36.0).max(120.0);
        let mut pinned_w = 0.0f32;
        let mut group_pills_w = 0.0f32;
        let mut normal_count = 0usize;
        let mut seen_groups: Vec<u64> = Vec::new();
        for (i, tab) in tabs.iter().enumerate() {
            if let Some(gid) = tab.group_id
                && let Some(g) = groups.iter().find(|g| g.id == gid)
            {
                if !seen_groups.contains(&gid) {
                    seen_groups.push(gid);
                    let lw = fonts.measure_text(&g.title, FONT_UI, 11.5, 600, false, 0.0);
                    group_pills_w += (lw + 18.0).clamp(28.0, 120.0) + 4.0;
                }
                if g.collapsed && i != active_tab {
                    continue;
                }
            }
            if tab.pinned {
                pinned_w += 42.0;
            } else {
                normal_count += 1;
            }
        }
        let avail_normal = (area_end - 8.0 - pinned_w - group_pills_w).max(60.0);
        let normal_w = if normal_count > 0 {
            (avail_normal / normal_count as f32).clamp(64.0, 215.0)
        } else {
            0.0
        };

        self.tab_rects.clear();
        let mut tx = 8.0f32;
        let mut placed_groups: Vec<u64> = Vec::new();
        for (i, tab) in tabs.iter().enumerate() {
            if let Some(gid) = tab.group_id
                && let Some(g) = groups.iter().find(|g| g.id == gid)
            {
                if !placed_groups.contains(&gid) {
                    placed_groups.push(gid);
                    let lw = fonts.measure_text(&g.title, FONT_UI, 11.5, 600, false, 0.0);
                    let pw = (lw + 18.0).clamp(28.0, 120.0);
                    self.tab_group_pills.push((
                        gid,
                        Rect {
                            x: tx,
                            y: 9.0,
                            width: pw,
                            height: 20.0,
                        },
                    ));
                    tx += pw + 4.0;
                }
                if g.collapsed && i != active_tab {
                    continue;
                }
            }
            if tx >= area_end {
                break;
            }
            if tab.pinned {
                let tr = Rect {
                    x: tx,
                    y: 5.0,
                    width: 38.0,
                    height: TAB_BAR_H - 5.0,
                };
                self.tab_rects.push((i, tr, Rect::default()));
                tx += 42.0;
            } else {
                let tr = Rect {
                    x: tx,
                    y: 5.0,
                    width: (normal_w - 4.0).max(40.0),
                    height: TAB_BAR_H - 5.0,
                };
                let cr = Rect {
                    x: tr.x + tr.width - 24.0,
                    y: tr.y + 7.0,
                    width: 18.0,
                    height: 18.0,
                };
                self.tab_rects.push((i, tr, cr));
                tx += normal_w;
            }
        }
        self.new_tab_btn = Rect {
            x: tx + 2.0,
            y: 5.0,
            width: 28.0,
            height: 28.0,
        };
        self.caption_drag_x0 = self.new_tab_btn.right() + 4.0;
        self.caption_drag_x1 = right_edge.max(self.caption_drag_x0);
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
    pub tab_groups: &'a [crate::tabs_meta::TabGroup],
    pub devtools_tab: DevToolsTab,
    pub console_view: Option<&'a console::ConsoleViewState>,
    pub network_view: Option<&'a network::NetworkViewState>,
    pub perf_state: Option<&'a perf::AppPerfState>,
    pub sources_view: Option<&'a sources::SourcesViewState>,
    pub app_view: Option<&'a application::AppViewState>,
    pub a11y_view: Option<&'a a11y_panel::A11yViewState>,
    pub password_prompt_label: Option<&'a str>,
    pub autofill_prompt_label: Option<&'a str>,
    pub mouse_pos: (f32, f32),
    pub anim_phase: f32,
    pub caret_visible: bool,
    pub is_maximized: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{Bookmark, BrowserStorage};
    use crate::tab::Tab;
    use ferrum_net::{HttpClient, Url};

    fn rgb_at(p: &Painter, x: f32, y: f32) -> [u8; 3] {
        let px = p.pixels[(y as u32 as usize) * p.width as usize + x as u32 as usize];
        [((px >> 16) & 255) as u8, ((px >> 8) & 255) as u8, (px & 255) as u8]
    }

    fn rgb(c: [u8; 4]) -> [u8; 3] {
        [c[0], c[1], c[2]]
    }

    fn srgb(c: u8) -> f64 {
        let v = c as f64 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    }

    fn contrast(a: [u8; 4], b: [u8; 4]) -> f64 {
        let lum = |c: [u8; 4]| 0.2126 * srgb(c[0]) + 0.7152 * srgb(c[1]) + 0.0722 * srgb(c[2]);
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn design_metrics_match_the_guide() {
        assert_eq!(TAB_BAR_H, 38.0);
        assert_eq!(TOOLBAR_H, 44.0);
        assert_eq!(BOOKMARK_BAR_H, 30.0);
        assert_eq!(CHROME_TOP_H, 112.0);
        assert_eq!(top_height(false), 82.0);
        assert_eq!(top_height(true), 112.0);
        assert_eq!(OMNIBOX_H, 32.0);
        assert_eq!(OMNIBOX_RADIUS, 8.0);
        assert_eq!(OMNIBOX_FOCUS_WIDTH, 2.0);
        assert_eq!(NAV_BTN_SIZE, 32.0);
        assert!((18.0..=20.0).contains(&NAV_ICON_SIZE));
        assert_eq!(HOVER_MS, 120);
        assert_eq!(TOOLTIP_DELAY_MS, 160);
    }

    #[test]
    fn palette_matches_brandbook_roles_and_contrast() {
        let dark = UiPalette::for_theme(true);
        assert_eq!(dark.page_bg, [16, 17, 20, 255]);
        assert_eq!(dark.panel_bg, [29, 31, 36, 255]);
        assert_eq!(dark.toolbar_bg, dark.panel_bg);
        assert_eq!(dark.tab_strip_bg, dark.page_bg);
        assert_eq!(dark.omnibox_bg, dark.page_bg);
        assert_eq!(dark.text, [245, 246, 248, 255]);
        assert_eq!(dark.muted, [174, 179, 189, 255]);
        assert_eq!(dark.link, [255, 120, 144, 255]);
        assert_eq!(dark.active_line, [255, 82, 111, 255]);
        assert_eq!(dark.omnibox_focus_border, dark.active_line);
        assert_eq!(dark.selection_bg, [98, 11, 32, 255]);
        assert_eq!(dark.btn_hover, [43, 47, 54, 255]);
        assert_eq!(dark.border, [65, 68, 77, 255]);
        assert_eq!(dark.primary, PRIMARY_BUTTON_BG);
        assert_eq!(dark.on_primary, [255, 255, 255, 255]);

        let light = UiPalette::for_theme(false);
        assert_eq!(light.page_bg, [241, 242, 245, 255]);
        assert_eq!(light.panel_bg, [255, 255, 255, 255]);
        assert_eq!(light.toolbar_bg, light.panel_bg);
        assert_eq!(light.tab_strip_bg, light.page_bg);
        assert_eq!(light.omnibox_bg, light.page_bg);
        assert_eq!(light.text, [32, 34, 39, 255]);
        assert_eq!(light.muted, [86, 93, 104, 255]);
        assert_eq!(light.link, [173, 13, 52, 255]);
        assert_eq!(light.active_line, [173, 13, 52, 255]);
        assert_eq!(light.omnibox_focus_border, light.active_line);
        assert_eq!(light.selection_bg, [250, 219, 225, 255]);
        assert_eq!(light.btn_hover, [229, 231, 236, 255]);
        assert_eq!(light.border, [204, 208, 216, 255]);
        assert_eq!(light.primary, PRIMARY_BUTTON_BG);
        assert_eq!(light.on_primary, [255, 255, 255, 255]);

        assert!(contrast(dark.text, dark.panel_bg) >= 15.0);
        assert!(contrast(light.text, light.panel_bg) >= 15.0);
        assert!(contrast(dark.muted, dark.panel_bg) >= 7.0);
        assert!(contrast(light.muted, light.panel_bg) >= 6.0);
        assert!(contrast(dark.on_primary, dark.primary) >= 4.9);
        assert!(contrast(light.on_primary, light.primary) >= 4.9);
        for palette in [dark, light] {
            for background in [palette.panel_bg, palette.selection_bg, palette.btn_hover] {
                assert!(contrast(palette.link, background) >= 4.5);
            }
        }
    }

    #[test]
    fn chrome_layout_follows_panel_metrics_and_bookmark_collapse() {
        let mut fonts = FontSystem::new();
        let bookmark = Bookmark {
            title: String::from("Example"),
            url: String::from("https://example.com/"),
        };
        let with_bar = ChromeLayout::compute(
            1440.0,
            900.0,
            3,
            1,
            std::slice::from_ref(&bookmark),
            true,
            &[],
            false,
            false,
            false,
            None,
            &mut fonts,
        );
        assert_eq!(with_bar.webpage_viewport.y, 112.0);
        assert_eq!(with_bar.back_btn.width, 32.0);
        assert_eq!(with_bar.back_btn.height, 32.0);
        assert_eq!(with_bar.fwd_btn.width, 32.0);
        assert_eq!(with_bar.reload_btn.width, 32.0);
        assert_eq!(with_bar.home_btn.width, 32.0);
        assert_eq!(with_bar.menu_btn.width, 32.0);
        assert_eq!(with_bar.omnibox_rect.height, 32.0);
        assert!(with_bar.back_btn.y >= TAB_BAR_H);
        assert!(with_bar.back_btn.bottom() <= TAB_BAR_H + TOOLBAR_H);
        assert!(with_bar.omnibox_rect.y >= TAB_BAR_H);
        assert!(with_bar.omnibox_rect.bottom() <= TAB_BAR_H + TOOLBAR_H);
        assert_eq!(with_bar.tab_rects.len(), 3);
        for (_, tr, cr) in &with_bar.tab_rects {
            assert!(tr.y >= 0.0 && tr.bottom() <= TAB_BAR_H);
            assert!(cr.x >= tr.x && cr.right() <= tr.right());
        }
        assert_eq!(with_bar.bookmark_chips.len(), 1);
        let (chip, _) = &with_bar.bookmark_chips[0];
        assert!(chip.y >= TAB_BAR_H + TOOLBAR_H && chip.bottom() <= CHROME_TOP_H);
        assert_eq!(chip.height, 24.0);

        let collapsed = ChromeLayout::compute(
            1440.0,
            900.0,
            1,
            0,
            &[],
            false,
            &[],
            false,
            false,
            false,
            None,
            &mut fonts,
        );
        assert_eq!(collapsed.webpage_viewport.y, 82.0);
        assert!(collapsed.bookmark_chips.is_empty());
    }

    fn paint_theme(dark: bool) -> (Painter, ChromeLayout) {
        motion::reset_for_test();
        let mut storage = BrowserStorage::in_memory();
        storage.settings.dark_mode = dark;
        storage.settings.show_bookmark_bar = false;
        let mut fonts = FontSystem::new();
        let tab = Tab::new(
            1,
            Url::parse("about:blank").unwrap(),
            HttpClient::new(),
            &mut storage,
            800.0,
            600.0,
        );
        let mut layout = ChromeLayout::compute(
            800.0,
            600.0,
            1,
            0,
            &[],
            false,
            &[],
            false,
            false,
            false,
            None,
            &mut fonts,
        );
        let mut painter = Painter::new(800, 600);
        let omnibox = TextInput::default();
        let find_input = TextInput::default();
        let repl_input = TextInput::default();
        paint_browser_chrome(
            &mut painter,
            &mut fonts,
            &mut layout,
            ChromeRenderState {
                tabs: std::slice::from_ref(&tab),
                active_tab: 0,
                storage: &storage,
                omnibox: &omnibox,
                find_input: &find_input,
                repl_input: &repl_input,
                focus: ActiveFocus::Page,
                suggestions: &[],
                selected_suggestion: None,
                show_find: false,
                show_devtools: false,
                show_site_info: false,
                panel: None,
                context_menu: None,
                tab_groups: &[],
                devtools_tab: DevToolsTab::Elements,
                console_view: None,
                network_view: None,
                perf_state: None,
                sources_view: None,
                app_view: None,
                a11y_view: None,
                password_prompt_label: None,
                autofill_prompt_label: None,
                mouse_pos: (0.0, 0.0),
                anim_phase: 0.0,
                caret_visible: false,
                is_maximized: false,
            },
        );
        (painter, layout)
    }

    #[test]
    fn chrome_render_uses_theme_palette_and_active_tab_line() {
        for dark in [true, false] {
            let pal = UiPalette::for_theme(dark);
            let (painter, layout) = paint_theme(dark);
            assert_eq!(
                rgb_at(&painter, 790.0, 10.0),
                rgb(pal.tab_strip_bg),
                "фон ряда вкладок, dark={dark}"
            );
            assert_eq!(
                rgb_at(&painter, 500.0, 40.0),
                rgb(pal.toolbar_bg),
                "фон панели навигации, dark={dark}"
            );
            let ob = layout.omnibox_rect;
            assert_eq!(
                rgb_at(&painter, ob.x + ob.width - 40.0, ob.y + 4.0),
                rgb(pal.omnibox_bg),
                "фон адресной строки, dark={dark}"
            );
            let tr = layout.tab_rects[0].1;
            let line_x = tr.x + TAB_SKEW + 2.0 + TAB_ACTIVE_LINE_W * 0.5;
            assert_eq!(
                rgb_at(&painter, line_x, tr.y + 1.0),
                rgb(pal.active_line),
                "линия активной вкладки 2 px, dark={dark}"
            );
        }
    }
}
