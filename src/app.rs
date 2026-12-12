//! Root `BrowserApp` state machine coordinating multi-tab browsing, Omnibox autocomplete,
//! keyboard shortcuts, scrollbar dragging, text selection, right-click context menus,
//! site-info security popups, Find-in-Page, DevTools, and 60 FPS rendering.

use crate::storage::BrowserStorage;
use crate::tab::{Tab, TabAction};
use crate::ui::{
    paint_browser_chrome, ActiveFocus, ChromeLayout, ChromeRenderState, ContextMenu,
    ContextMenuAction, DevToolsTab, TextInput, CHROME_TOP_H,
};
use ferrum_net::{HttpClient, Url};
use ferrum_platform::{Clipboard, CursorIcon, Key, Modifiers, MouseButton, PlatformWindow, WindowEvent};
use ferrum_render::{FontSystem, Painter};
use std::time::Instant;

pub struct BrowserApp {
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    pub closed_tabs: Vec<Url>,
    next_tab_id: u32,

    pub storage: BrowserStorage,
    pub http: HttpClient,
    pub fonts: FontSystem,
    pub painter: Painter,
    pub chrome_layout: ChromeLayout,

    pub omnibox: TextInput,
    pub find_input: TextInput,
    pub repl_input: TextInput,
    pub focus: ActiveFocus,

    pub suggestions: Vec<(String, String)>,
    pub selected_suggestion: Option<usize>,

    pub show_find: bool,
    pub show_devtools: bool,
    pub show_site_info: bool,
    pub context_menu: Option<ContextMenu>,
    pub devtools_tab: DevToolsTab,

    pub mouse_pos: (f32, f32),
    pub dragging_scrollbar: Option<f32>,
    pub dragging_omnibox: bool,
    pub should_quit: bool,
    pub needs_redraw: bool,
    start_time: Instant,
    caret_epoch: Instant,
    last_caret_on: bool,
    last_focused_node: Option<ferrum_html::NodeId>,
}

impl BrowserApp {
    pub fn new(width: u32, height: u32, initial_url_arg: Option<&str>) -> Self {
        let mut storage = BrowserStorage::load();
        let http = HttpClient::with_persistent_profile(&BrowserStorage::data_dir());
        let mut fonts = FontSystem::new();
        let painter = Painter::new(width, height);

        let start_raw = initial_url_arg
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&storage.settings.home_url);
        let first_url = Url::from_user_input(start_raw, &storage.settings.search_template);

        let vp_w = (width as f32 - 12.0).max(200.0);
        let vp_h = (height as f32 - CHROME_TOP_H).max(200.0);
        let first_tab = Tab::new(1, first_url.clone(), http.clone(), &mut storage, vp_w, vp_h);

        let mut omnibox = TextInput::default();
        omnibox.set_text(&first_tab.url.to_string());

        let chrome_layout = ChromeLayout::compute(
            width as f32,
            height as f32,
            1,
            0,
            &storage.bookmarks,
            &[],
            false,
            false,
            false,
            None,
            &mut fonts,
        );

        Self {
            tabs: vec![first_tab],
            active_tab: 0,
            closed_tabs: Vec::new(),
            next_tab_id: 2,
            storage,
            http,
            fonts,
            painter,
            chrome_layout,
            omnibox,
            find_input: TextInput::default(),
            repl_input: TextInput::default(),
            focus: ActiveFocus::Page,
            suggestions: Vec::new(),
            selected_suggestion: None,
            show_find: false,
            show_devtools: false,
            show_site_info: false,
            context_menu: None,
            devtools_tab: DevToolsTab::Elements,
            mouse_pos: (0.0, 0.0),
            dragging_scrollbar: None,
            dragging_omnibox: false,
            should_quit: false,
            needs_redraw: true,
            start_time: Instant::now(),
            caret_epoch: Instant::now(),
            last_caret_on: true,
            last_focused_node: None,
        }
    }

    fn caret_is_visible(&self) -> bool {
        (self.caret_epoch.elapsed().as_millis() / 530) % 2 == 0
    }

    fn reset_caret_blink(&mut self) {
        self.caret_epoch = Instant::now();
        self.last_caret_on = true;
    }

    pub fn cur_tab(&self) -> &Tab {
        &self.tabs[self.active_tab]
    }

    pub fn cur_tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active_tab]
    }

    pub fn window_title(&self) -> String {
        format!("{} — Ferrum Browser", self.cur_tab().title)
    }

    pub fn has_active_animations_or_loading(&self) -> bool {
        self.tabs.iter().any(|t| t.is_loading())
            || self
                .cur_tab()
                .js
                .as_ref()
                .map(|j| j.has_active_animations())
                .unwrap_or(false)
    }

    pub fn sync_omnibox_from_active_tab(&mut self) {
        if self.focus != ActiveFocus::Omnibox {
            let u = self.cur_tab().url.to_string();
            self.omnibox.set_text(&u);
        }
    }

    pub fn open_new_tab(&mut self, url: Url, switch_to: bool) {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let vp = self.chrome_layout.webpage_viewport;
        let tab = Tab::new(
            id,
            url,
            self.http.clone(),
            &mut self.storage,
            vp.width,
            vp.height,
        );
        self.tabs.push(tab);
        if switch_to {
            self.active_tab = self.tabs.len() - 1;
            self.focus = ActiveFocus::Page;
            self.sync_omnibox_from_active_tab();
        }
        self.needs_redraw = true;
    }

    pub fn flush_all_tabs_storage(&mut self) {
        for tab in &mut self.tabs {
            if let Some(js) = &mut tab.js
                && js.local_storage_dirty
            {
                let orig = js.base_url.origin();
                self.storage.save_origin_local_storage(&orig, &js.local_storage);
                js.local_storage_dirty = false;
            }
        }
        self.http.cookies.save();
        self.storage.save_all();
    }

    pub fn close_tab(&mut self, index: usize) {
        if let Some(tab) = self.tabs.get_mut(index) {
            if let Some(js) = &mut tab.js
                && js.local_storage_dirty
            {
                let orig = js.base_url.origin();
                self.storage.save_origin_local_storage(&orig, &js.local_storage);
                js.local_storage_dirty = false;
            }
            let closing_url = tab.url.clone();
            if closing_url.to_string() != "about:blank" {
                self.closed_tabs.push(closing_url);
                if self.closed_tabs.len() > 32 {
                    self.closed_tabs.remove(0);
                }
            }
        }
        if self.tabs.len() <= 1 {
            let home = Url::from_user_input(
                &self.storage.settings.home_url.clone(),
                &self.storage.settings.search_template.clone(),
            );
            self.tabs[0].navigate(home, true, &mut self.storage);
            self.sync_omnibox_from_active_tab();
            self.needs_redraw = true;
            return;
        }
        self.tabs.remove(index);
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        } else if index < self.active_tab {
            self.active_tab -= 1;
        }
        self.sync_omnibox_from_active_tab();
        self.needs_redraw = true;
    }

    pub fn reopen_closed_tab(&mut self) -> bool {
        if let Some(url) = self.closed_tabs.pop() {
            self.open_new_tab(url, true);
            true
        } else {
            false
        }
    }

    pub fn toggle_theme(&mut self, window: &mut PlatformWindow) {
        self.storage.settings.dark_mode = !self.storage.settings.dark_mode;
        let dark = self.storage.settings.dark_mode;
        self.storage.save_settings();
        window.set_dark_mode(dark);

        for tab in &mut self.tabs {
            tab.dark_mode = dark;
            if tab.url.scheme == "about" {
                tab.reload(&mut self.storage);
            } else {
                tab.needs_style_and_layout = true;
                tab.needs_repaint = true;
            }
        }
        self.needs_redraw = true;
    }

    fn update_omnibox_suggestions(&mut self) {
        self.suggestions.clear();
        self.selected_suggestion = None;
        let q = self.omnibox.text.trim().to_lowercase();
        if q.is_empty() {
            return;
        }

        let builtins = [
            ("Главная страница Ferrum", "about:home"),
            ("3D WebGL Shader Studio", "about:webgl"),
            ("WebAssembly Binary VM Lab", "about:wasm"),
            ("HTML5 / CSS3 / JS Showcase", "about:demo"),
            ("Закладки", "about:bookmarks"),
            ("История посещений", "about:history"),
            ("Загрузки", "about:downloads"),
            ("HTTP Кэш и Куки", "about:cache"),
            ("Настройки", "about:settings"),
        ];
        for (t, u) in builtins {
            if u.contains(&q) || t.to_lowercase().contains(&q) {
                self.suggestions.push((t.to_owned(), u.to_owned()));
            }
        }
        for b in &self.storage.bookmarks {
            if (b.url.to_lowercase().contains(&q) || b.title.to_lowercase().contains(&q))
                && !self.suggestions.iter().any(|(_, u)| u == &b.url)
            {
                self.suggestions.push((b.title.clone(), b.url.clone()));
            }
        }
        for h in self.storage.history.iter().rev() {
            if self.suggestions.len() >= 6 {
                break;
            }
            if (h.url.to_lowercase().contains(&q) || h.title.to_lowercase().contains(&q))
                && !self.suggestions.iter().any(|(_, u)| u == &h.url)
            {
                self.suggestions.push((h.title.clone(), h.url.clone()));
            }
        }
    }

    pub fn tick(&mut self, window: &mut PlatformWindow) {
        let mut new_tabs = Vec::new();
        let mut title_changed = false;

        for (idx, tab) in self.tabs.iter_mut().enumerate() {
            match tab.tick(&mut self.storage) {
                TabAction::OpenNewTab(u) => new_tabs.push(u),
                TabAction::TitleOrUrlChanged if idx == self.active_tab => {
                    title_changed = true;
                }
                _ => {}
            }
            if idx == self.active_tab && tab.needs_repaint {
                self.needs_redraw = true;
            }
        }

        for u in new_tabs {
            self.open_new_tab(u, false);
        }
        if title_changed {
            self.sync_omnibox_from_active_tab();
            window.set_title(&self.window_title());
            self.needs_redraw = true;
        }
        if self.cur_tab().is_loading() {
            self.needs_redraw = true;
        }
        let cur_focused = self.cur_tab().interaction.focused;
        if cur_focused != self.last_focused_node {
            self.last_focused_node = cur_focused;
            self.reset_caret_blink();
            self.needs_redraw = true;
        }
        let has_caret = self.focus != ActiveFocus::Page || cur_focused.is_some();
        if has_caret {
            let caret_on = self.caret_is_visible();
            if caret_on != self.last_caret_on {
                self.last_caret_on = caret_on;
                self.needs_redraw = true;
            }
        }
    }

    pub fn handle_event(&mut self, event: WindowEvent, window: &mut PlatformWindow) {
        match event {
            WindowEvent::CloseRequested => {
                // Persist per-origin localStorage, cookies, bookmarks & history before shutdown
                self.flush_all_tabs_storage();
                self.should_quit = true;
            }
            WindowEvent::Resized { width, height, .. } => {
                self.painter.resize(width, height);
                self.needs_redraw = true;
            }
            WindowEvent::RedrawRequested => {
                self.needs_redraw = true;
            }
            WindowEvent::FocusChanged(focused) => {
                if !focused {
                    self.dragging_scrollbar = None;
                    self.dragging_omnibox = false;
                }
                self.needs_redraw = true;
            }
            WindowEvent::MouseMove { x, y, modifiers } => {
                self.mouse_pos = (x, y);

                if let Some(grab_offset) = self.dragging_scrollbar {
                    let track = self.chrome_layout.scrollbar_track;
                    let thumb_h = self.chrome_layout.scrollbar_thumb.height.max(24.0);
                    let avail = (track.height - thumb_h).max(1.0);
                    let frac = ((y - track.y - grab_offset) / avail).clamp(0.0, 1.0);
                    let max_sy = self.cur_tab().max_scroll_y();
                    self.cur_tab_mut().scroll_y = frac * max_sy;
                    self.needs_redraw = true;
                    return;
                }

                if self.dragging_omnibox {
                    let ob = self.chrome_layout.omnibox_rect;
                    self.omnibox.set_cursor_from_x(
                        x - (ob.x + 30.0),
                        &mut self.fonts,
                        "Segoe UI",
                        13.5,
                        true,
                    );
                    self.needs_redraw = true;
                    return;
                }

                let cursor = self.compute_hover_cursor(x, y, modifiers);
                window.set_cursor(cursor);
                if y < CHROME_TOP_H + 230.0
                    || self.context_menu.is_some()
                    || self.show_site_info
                    || self.cur_tab().needs_repaint
                {
                    self.needs_redraw = true;
                }
            }
            WindowEvent::MouseDown {
                button,
                x,
                y,
                modifiers,
            } => {
                self.mouse_pos = (x, y);
                self.reset_caret_blink();
                self.handle_mouse_down(button, x, y, modifiers, window);
            }
            WindowEvent::MouseUp {
                button,
                x,
                y,
                modifiers,
            } => {
                self.mouse_pos = (x, y);
                self.dragging_scrollbar = None;
                self.dragging_omnibox = false;

                let vp = self.chrome_layout.webpage_viewport;
                if vp.contains(x, y) && !self.is_point_in_floating_ui(x, y) {
                    let action = self.tabs[self.active_tab].handle_mouse_up(
                        vp,
                        button,
                        x,
                        y,
                        modifiers,
                        &mut self.storage,
                    );
                    match action {
                        TabAction::OpenNewTab(u) => self.open_new_tab(u, true),
                        TabAction::TitleOrUrlChanged => {
                            self.sync_omnibox_from_active_tab();
                            window.set_title(&self.window_title());
                        }
                        TabAction::None => {}
                    }
                    self.needs_redraw = true;
                } else {
                    self.tabs[self.active_tab].cancel_pointer_drag();
                }
            }
            WindowEvent::MouseWheel {
                delta_x,
                delta_y,
                x,
                y,
                modifiers,
            } => {
                if modifiers.ctrl {
                    let cur_z = self.cur_tab().zoom;
                    self.cur_tab_mut().set_zoom(cur_z + delta_y * 0.1);
                } else {
                    let vp = self.chrome_layout.webpage_viewport;
                    self.cur_tab_mut()
                        .scroll_at(vp, x, y, -delta_x * 48.0, -delta_y * 64.0);
                }
                self.needs_redraw = true;
            }
            WindowEvent::KeyDown {
                key,
                code,
                key_code,
                modifiers,
                ..
            } => {
                self.reset_caret_blink();
                self.handle_key_down(key, &code, key_code, modifiers, window);
            }
            WindowEvent::CharInput(ch) => {
                self.reset_caret_blink();
                match self.focus {
                    ActiveFocus::Omnibox => {
                        self.omnibox.insert_str(&ch.to_string());
                        self.update_omnibox_suggestions();
                        self.needs_redraw = true;
                    }
                    ActiveFocus::FindBar => {
                        self.find_input.insert_str(&ch.to_string());
                        let q = self.find_input.text.clone();
                        self.cur_tab_mut().update_find_query(&q);
                        self.needs_redraw = true;
                    }
                    ActiveFocus::ConsoleRepl => {
                        self.repl_input.insert_str(&ch.to_string());
                        self.needs_redraw = true;
                    }
                    ActiveFocus::Page => {
                        if self.cur_tab_mut().handle_char_input(ch) {
                            self.needs_redraw = true;
                        }
                    }
                }
            }
            WindowEvent::KeyUp { .. } => {}
        }
    }

    fn is_point_in_floating_ui(&self, x: f32, y: f32) -> bool {
        let cl = &self.chrome_layout;
        if self.focus == ActiveFocus::Omnibox
            && cl.suggestion_rows.iter().any(|(r, _)| r.contains(x, y))
        {
            return true;
        }
        if self.show_find && cl.find_box_rect.contains(x, y) {
            return true;
        }
        if self.show_site_info && cl.site_info_rect.contains(x, y) {
            return true;
        }
        if self.context_menu.is_some() && cl.context_menu_rect.contains(x, y) {
            return true;
        }
        false
    }

    fn compute_hover_cursor(&mut self, x: f32, y: f32, mods: Modifiers) -> CursorIcon {
        let cl = &self.chrome_layout;
        if self.context_menu.is_some() {
            if cl.context_menu_rect.contains(x, y) {
                return CursorIcon::Pointer;
            }
        }
        if cl.omnibox_rect.contains(x, y)
            && !cl.star_btn.contains(x, y)
            && !cl.lock_btn.contains(x, y)
        {
            return CursorIcon::Text;
        }
        if self.show_find
            && cl.find_box_rect.contains(x, y)
            && !cl.find_prev_btn.contains(x, y)
            && !cl.find_next_btn.contains(x, y)
            && !cl.find_close_btn.contains(x, y)
        {
            return CursorIcon::Text;
        }
        if self.show_devtools
            && self.devtools_tab == DevToolsTab::Console
            && cl.devtools_repl_rect.contains(x, y)
        {
            return CursorIcon::Text;
        }
        if y < CHROME_TOP_H || self.is_point_in_floating_ui(x, y) {
            if cl.new_tab_btn.contains(x, y)
                || cl.back_btn.contains(x, y)
                || cl.fwd_btn.contains(x, y)
                || cl.reload_btn.contains(x, y)
                || cl.home_btn.contains(x, y)
                || cl.star_btn.contains(x, y)
                || cl.lock_btn.contains(x, y)
                || cl.find_btn.contains(x, y)
                || cl.theme_btn.contains(x, y)
                || cl.devtools_btn.contains(x, y)
                || cl.zoom_out_btn.contains(x, y)
                || cl.zoom_reset_btn.contains(x, y)
                || cl.zoom_in_btn.contains(x, y)
                || cl.tab_rects.iter().any(|(_, tr, _)| tr.contains(x, y))
                || cl.bookmark_chips.iter().any(|(cr, _)| cr.contains(x, y))
                || cl.suggestion_rows.iter().any(|(sr, _)| sr.contains(x, y))
                || cl.context_menu_rows.iter().any(|(rr, _)| rr.contains(x, y))
                || (self.show_site_info && cl.site_info_clear_btn.contains(x, y))
            {
                return CursorIcon::Pointer;
            }
            return CursorIcon::Default;
        }

        let vp = cl.webpage_viewport;
        if vp.contains(x, y) {
            return self.cur_tab_mut().handle_mouse_move(vp, x, y, mods);
        }
        CursorIcon::Default
    }

    fn handle_mouse_down(
        &mut self,
        button: MouseButton,
        x: f32,
        y: f32,
        mods: Modifiers,
        window: &mut PlatformWindow,
    ) {
        // 0. Dismiss site-info overlay on any click outside it (except lock button, which toggles it)
        if self.show_site_info
            && !self.chrome_layout.site_info_rect.contains(x, y)
            && !self.chrome_layout.lock_btn.contains(x, y)
        {
            self.show_site_info = false;
            self.needs_redraw = true;
        }

        // 1. Context menu rows take absolute priority
        if self.context_menu.is_some() {
            let hit_action = self
                .chrome_layout
                .context_menu_rows
                .iter()
                .find(|(r, _)| r.contains(x, y))
                .map(|(_, a)| a.clone());
            self.context_menu = None;
            self.needs_redraw = true;
            if let Some(act) = hit_action {
                self.run_context_menu_action(act, window);
            }
            return;
        }

        if button == MouseButton::Right {
            self.open_context_menu(x, y);
            return;
        }

        // 2. Omnibox Autocomplete Dropdown
        if self.focus == ActiveFocus::Omnibox && button == MouseButton::Left {
            let hit_sug = self
                .chrome_layout
                .suggestion_rows
                .iter()
                .find(|(r, _)| r.contains(x, y))
                .map(|(_, u)| u.clone());
            if let Some(target_str) = hit_sug {
                self.navigate_active_from_string(&target_str, window);
                return;
            }
        }

        // 3. Site info popup button
        if self.show_site_info {
            if self.chrome_layout.site_info_clear_btn.contains(x, y) {
                self.http.cache.clear();
                self.http.cookies.clear();
                self.show_site_info = false;
                self.needs_redraw = true;
                return;
            }
            if self.chrome_layout.site_info_rect.contains(x, y) {
                return;
            }
        }

        // 4. Custom Titlebar Window Controls (`—`, `□`, `✕`) & Tab Strip clicks
        if button == MouseButton::Left {
            if self.chrome_layout.win_min_btn.contains(x, y) {
                window.minimize();
                return;
            }
            if self.chrome_layout.win_max_btn.contains(x, y) {
                window.toggle_maximize();
                self.needs_redraw = true;
                return;
            }
            if self.chrome_layout.win_close_btn.contains(x, y) {
                self.flush_all_tabs_storage();
                self.should_quit = true;
                return;
            }
        }
        let tab_hit = self
            .chrome_layout
            .tab_rects
            .iter()
            .find(|(_, tr, _)| tr.contains(x, y))
            .map(|(idx, _, cr)| (*idx, *cr));
        if let Some((idx, cr)) = tab_hit {
            if cr.contains(x, y) && button == MouseButton::Left {
                self.close_tab(idx);
                window.set_title(&self.window_title());
                return;
            }
            if button == MouseButton::Middle {
                self.close_tab(idx);
                window.set_title(&self.window_title());
            } else if button == MouseButton::Left {
                self.active_tab = idx;
                self.focus = ActiveFocus::Page;
                self.sync_omnibox_from_active_tab();
                window.set_title(&self.window_title());
                self.needs_redraw = true;
            }
            return;
        }
        if self.chrome_layout.new_tab_btn.contains(x, y) && button == MouseButton::Left {
            let home = Url::from_user_input(
                &self.storage.settings.home_url.clone(),
                &self.storage.settings.search_template.clone(),
            );
            self.open_new_tab(home, true);
            window.set_title(&self.window_title());
            return;
        }

        if button != MouseButton::Left && !self.chrome_layout.webpage_viewport.contains(x, y) {
            return;
        }

        // 5. Toolbar buttons & Omnibox
        let cl = &self.chrome_layout;
        if cl.back_btn.contains(x, y) {
            self.tabs[self.active_tab].go_back(&mut self.storage);
            self.focus = ActiveFocus::Page;
            self.sync_omnibox_from_active_tab();
            window.set_title(&self.window_title());
            self.needs_redraw = true;
            return;
        }
        if cl.fwd_btn.contains(x, y) {
            self.tabs[self.active_tab].go_forward(&mut self.storage);
            self.focus = ActiveFocus::Page;
            self.sync_omnibox_from_active_tab();
            window.set_title(&self.window_title());
            self.needs_redraw = true;
            return;
        }
        if cl.reload_btn.contains(x, y) {
            if mods.shift || self.cur_tab().is_loading() {
                if self.cur_tab().is_loading() {
                    self.cur_tab_mut().stop_loading();
                } else {
                    self.tabs[self.active_tab].reload_bypass_cache(&mut self.storage);
                }
            } else {
                self.tabs[self.active_tab].reload(&mut self.storage);
            }
            self.needs_redraw = true;
            return;
        }
        if cl.home_btn.contains(x, y) {
            let home = self.storage.settings.home_url.clone();
            self.navigate_active_from_string(&home, window);
            return;
        }
        if cl.lock_btn.contains(x, y) {
            self.show_site_info = !self.show_site_info;
            self.needs_redraw = true;
            return;
        }
        if cl.star_btn.contains(x, y) {
            let title = self.cur_tab().title.clone();
            let url = self.cur_tab().url.to_string();
            self.storage.toggle_bookmark(&title, &url);
            if url == "about:bookmarks" || url == "about:home" {
                self.tabs[self.active_tab].reload(&mut self.storage);
            }
            self.needs_redraw = true;
            return;
        }
        if cl.omnibox_rect.contains(x, y) {
            let was_focused = self.focus == ActiveFocus::Omnibox;
            self.focus = ActiveFocus::Omnibox;
            if !was_focused {
                self.omnibox.select_all();
            } else {
                let ob = cl.omnibox_rect;
                self.omnibox.set_cursor_from_x(
                    x - (ob.x + 30.0),
                    &mut self.fonts,
                    "Segoe UI",
                    13.5,
                    mods.shift,
                );
                self.dragging_omnibox = true;
            }
            self.suggestions.clear();
            self.needs_redraw = true;
            return;
        }
        if cl.zoom_out_btn.contains(x, y) {
            let z = self.cur_tab().zoom;
            self.cur_tab_mut().set_zoom(z - 0.1);
            self.needs_redraw = true;
            return;
        }
        if cl.zoom_reset_btn.contains(x, y) {
            self.cur_tab_mut().set_zoom(1.0);
            self.needs_redraw = true;
            return;
        }
        if cl.zoom_in_btn.contains(x, y) {
            let z = self.cur_tab().zoom;
            self.cur_tab_mut().set_zoom(z + 0.1);
            self.needs_redraw = true;
            return;
        }
        if cl.find_btn.contains(x, y) {
            self.show_find = !self.show_find;
            if self.show_find {
                self.focus = ActiveFocus::FindBar;
                self.find_input.select_all();
            } else {
                self.focus = ActiveFocus::Page;
                self.cur_tab_mut().search_matches.clear();
            }
            self.needs_redraw = true;
            return;
        }
        if cl.theme_btn.contains(x, y) {
            self.toggle_theme(window);
            return;
        }
        if cl.devtools_btn.contains(x, y) {
            self.show_devtools = !self.show_devtools;
            self.needs_redraw = true;
            return;
        }

        // 6. Bookmarks Bar clicks
        let bm_hit = self
            .chrome_layout
            .bookmark_chips
            .iter()
            .find(|(r, _)| r.contains(x, y))
            .map(|(_, u)| u.clone());
        if let Some(bm_url) = bm_hit {
            self.navigate_active_from_string(&bm_url, window);
            return;
        }

        // 7. Floating Find Bar clicks
        if self.show_find && self.chrome_layout.find_box_rect.contains(x, y) {
            if self.chrome_layout.find_prev_btn.contains(x, y) {
                self.cur_tab_mut().step_find_match(false);
            } else if self.chrome_layout.find_next_btn.contains(x, y) {
                self.cur_tab_mut().step_find_match(true);
            } else if self.chrome_layout.find_close_btn.contains(x, y) {
                self.show_find = false;
                self.focus = ActiveFocus::Page;
                self.cur_tab_mut().search_matches.clear();
            } else {
                self.focus = ActiveFocus::FindBar;
            }
            self.needs_redraw = true;
            return;
        }

        // 8. Scrollbar dragging
        if self.chrome_layout.scrollbar_track.contains(x, y) {
            let thumb = self.chrome_layout.scrollbar_thumb;
            if thumb.contains(x, y) {
                self.dragging_scrollbar = Some(y - thumb.y);
            } else {
                let track = self.chrome_layout.scrollbar_track;
                let frac = ((y - track.y) / track.height.max(1.0)).clamp(0.0, 1.0);
                let max_sy = self.cur_tab().max_scroll_y();
                self.cur_tab_mut().scroll_y = frac * max_sy;
                self.dragging_scrollbar = Some(thumb.height * 0.5);
            }
            self.needs_redraw = true;
            return;
        }

        // 9. DevTools clicks
        if self.show_devtools && self.chrome_layout.devtools_rect.contains(x, y) {
            for (i, kind) in [
                DevToolsTab::Elements,
                DevToolsTab::Console,
                DevToolsTab::Network,
            ]
            .into_iter()
            .enumerate()
            {
                if self.chrome_layout.devtools_tab_btns[i].contains(x, y) {
                    self.devtools_tab = kind;
                    if kind == DevToolsTab::Console {
                        self.focus = ActiveFocus::ConsoleRepl;
                    }
                    self.needs_redraw = true;
                    return;
                }
            }
            if self.devtools_tab == DevToolsTab::Console
                && self.chrome_layout.devtools_repl_rect.contains(x, y)
            {
                self.focus = ActiveFocus::ConsoleRepl;
                self.needs_redraw = true;
                return;
            }
            return;
        }

        // 10. Webpage Viewport clicks
        let vp = self.chrome_layout.webpage_viewport;
        if vp.contains(x, y) {
            self.focus = ActiveFocus::Page;
            self.suggestions.clear();
            self.sync_omnibox_from_active_tab();
            self.cur_tab_mut().handle_mouse_down(vp, button, x, y, mods);
            self.needs_redraw = true;
        }
    }

    fn open_context_menu(&mut self, x: f32, y: f32) {
        self.show_site_info = false;
        let vp = self.chrome_layout.webpage_viewport;
        let mut items: Vec<(String, ContextMenuAction)> = Vec::new();
        let tab = self.cur_tab();
        let hit = if vp.contains(x, y) {
            tab.hit_test(vp, x, y)
        } else {
            None
        };
        let hit_link = hit
            .as_ref()
            .and_then(|h| h.link_href.as_ref())
            .map(|href| {
                tab.resolve_base_url
                    .join(href)
                    .map(|u| u.to_string())
                    .unwrap_or_else(|_| href.clone())
            });
        let hovered_link = hit_link.or_else(|| {
            if vp.contains(x, y) {
                tab.hovered_link.clone()
            } else {
                None
            }
        });

        if let Some(link) = hovered_link {
            items.push((
                String::from("Открыть ссылку в новой вкладке"),
                ContextMenuAction::OpenLinkNewTab(link.clone()),
            ));
            items.push((String::from("Копировать адрес ссылки"), ContextMenuAction::CopyLink(link)));
        }
        if !tab.selected_text.is_empty() {
            items.push((String::from("Копировать выделенный текст"), ContextMenuAction::CopySelection));
        }
        items.push((String::from("Назад"), ContextMenuAction::Back));
        items.push((String::from("Вперёд"), ContextMenuAction::Forward));
        items.push((String::from("Перезагрузить"), ContextMenuAction::Reload));
        items.push((String::from("Просмотреть исходный код"), ContextMenuAction::ViewSource));
        if vp.contains(x, y) {
            let node = hit.map(|h| h.node);
            items.push((String::from("Исследовать элемент"), ContextMenuAction::InspectElement(node)));
        }

        self.context_menu = Some(ContextMenu { x, y, items });
        self.needs_redraw = true;
    }

    fn run_context_menu_action(&mut self, act: ContextMenuAction, window: &mut PlatformWindow) {
        match act {
            ContextMenuAction::Back => {
                self.tabs[self.active_tab].go_back(&mut self.storage);
                self.sync_omnibox_from_active_tab();
                window.set_title(&self.window_title());
            }
            ContextMenuAction::Forward => {
                self.tabs[self.active_tab].go_forward(&mut self.storage);
                self.sync_omnibox_from_active_tab();
                window.set_title(&self.window_title());
            }
            ContextMenuAction::Reload => {
                self.tabs[self.active_tab].reload(&mut self.storage);
            }
            ContextMenuAction::OpenLinkNewTab(link) => {
                if let Ok(u) = self.cur_tab().resolve_base_url.join(&link) {
                    self.open_new_tab(u, true);
                    window.set_title(&self.window_title());
                }
            }
            ContextMenuAction::CopyLink(link) => {
                Clipboard::set_text(&link);
            }
            ContextMenuAction::CopySelection => {
                self.cur_tab_mut().copy_selected_text();
            }
            ContextMenuAction::ViewSource => {
                let cur = self.cur_tab().url.to_string();
                if !cur.starts_with("view-source:") {
                    if let Ok(u) = Url::parse(&format!("view-source:{cur}")) {
                        self.open_new_tab(u, true);
                        window.set_title(&self.window_title());
                    }
                }
            }
            ContextMenuAction::InspectElement(node) => {
                self.show_devtools = true;
                self.devtools_tab = DevToolsTab::Elements;
                self.cur_tab_mut().inspected_node = node;
            }
        }
        self.needs_redraw = true;
    }

    fn handle_key_down(
        &mut self,
        key: Key,
        code: &str,
        key_code: u32,
        mods: Modifiers,
        window: &mut PlatformWindow,
    ) {
        // Dismiss overlays on Escape first
        if key == Key::Escape {
            if self.context_menu.is_some() {
                self.context_menu = None;
                self.needs_redraw = true;
                return;
            }
            if self.show_site_info {
                self.show_site_info = false;
                self.needs_redraw = true;
                return;
            }
        }

        // Global Browser Shortcuts
        if mods.ctrl && !mods.alt {
            match key {
                Key::Char('t') => {
                    if mods.shift {
                        if self.reopen_closed_tab() {
                            window.set_title(&self.window_title());
                        }
                    } else {
                        let home = Url::from_user_input(
                            &self.storage.settings.home_url.clone(),
                            &self.storage.settings.search_template.clone(),
                        );
                        self.open_new_tab(home, true);
                        window.set_title(&self.window_title());
                    }
                    return;
                }
                Key::Char('h') => {
                    if let Ok(u) = Url::parse("about:history") {
                        self.open_new_tab(u, true);
                        window.set_title(&self.window_title());
                    }
                    return;
                }
                Key::Char('j') => {
                    if let Ok(u) = Url::parse("about:downloads") {
                        self.open_new_tab(u, true);
                        window.set_title(&self.window_title());
                    }
                    return;
                }
                Key::Char('i') if mods.shift => {
                    self.show_devtools = !self.show_devtools;
                    self.needs_redraw = true;
                    return;
                }
                Key::Char('w') => {
                    self.close_tab(self.active_tab);
                    window.set_title(&self.window_title());
                    return;
                }
                Key::Tab => {
                    let n = self.tabs.len();
                    if n > 1 {
                        self.active_tab = if mods.shift {
                            (self.active_tab + n - 1) % n
                        } else {
                            (self.active_tab + 1) % n
                        };
                        self.sync_omnibox_from_active_tab();
                        window.set_title(&self.window_title());
                        self.needs_redraw = true;
                    }
                    return;
                }
                Key::Char('l') => {
                    self.focus = ActiveFocus::Omnibox;
                    self.omnibox.select_all();
                    self.needs_redraw = true;
                    return;
                }
                Key::Char('r') => {
                    if mods.shift {
                        self.tabs[self.active_tab].reload_bypass_cache(&mut self.storage);
                    } else {
                        self.tabs[self.active_tab].reload(&mut self.storage);
                    }
                    self.needs_redraw = true;
                    return;
                }
                Key::Char('d') => {
                    let title = self.cur_tab().title.clone();
                    let url = self.cur_tab().url.to_string();
                    self.storage.toggle_bookmark(&title, &url);
                    self.needs_redraw = true;
                    return;
                }
                Key::Char('f') => {
                    self.show_find = true;
                    self.focus = ActiveFocus::FindBar;
                    self.find_input.select_all();
                    self.needs_redraw = true;
                    return;
                }
                Key::Char('u') => {
                    let cur = self.cur_tab().url.to_string();
                    if !cur.starts_with("view-source:") {
                        if let Ok(u) = Url::parse(&format!("view-source:{cur}")) {
                            self.open_new_tab(u, true);
                            window.set_title(&self.window_title());
                        }
                    }
                    return;
                }
                Key::Plus => {
                    let z = self.cur_tab().zoom;
                    self.cur_tab_mut().set_zoom(z + 0.1);
                    self.needs_redraw = true;
                    return;
                }
                Key::Minus => {
                    let z = self.cur_tab().zoom;
                    self.cur_tab_mut().set_zoom(z - 0.1);
                    self.needs_redraw = true;
                    return;
                }
                Key::Char('0') => {
                    self.cur_tab_mut().set_zoom(1.0);
                    self.needs_redraw = true;
                    return;
                }
                Key::Char(d @ '1'..='9') => {
                    let idx = (d as usize) - ('1' as usize);
                    if idx < self.tabs.len() {
                        self.active_tab = idx;
                        self.sync_omnibox_from_active_tab();
                        window.set_title(&self.window_title());
                        self.needs_redraw = true;
                    }
                    return;
                }
                _ => {}
            }
        }

        if mods.alt && !mods.ctrl {
            match key {
                Key::Left => {
                    self.tabs[self.active_tab].go_back(&mut self.storage);
                    self.sync_omnibox_from_active_tab();
                    window.set_title(&self.window_title());
                    self.needs_redraw = true;
                    return;
                }
                Key::Right => {
                    self.tabs[self.active_tab].go_forward(&mut self.storage);
                    self.sync_omnibox_from_active_tab();
                    window.set_title(&self.window_title());
                    self.needs_redraw = true;
                    return;
                }
                _ => {}
            }
        }

        match key {
            Key::F5 => {
                if mods.ctrl || mods.shift {
                    self.tabs[self.active_tab].reload_bypass_cache(&mut self.storage);
                } else {
                    self.tabs[self.active_tab].reload(&mut self.storage);
                }
                self.needs_redraw = true;
                return;
            }
            Key::F12 => {
                self.show_devtools = !self.show_devtools;
                self.needs_redraw = true;
                return;
            }
            _ => {}
        }

        // Focused UI widget key handling
        match self.focus {
            ActiveFocus::Omnibox => match key {
                Key::Enter => {
                    let raw = if let Some(idx) = self.selected_suggestion
                        && let Some((_, u)) = self.suggestions.get(idx)
                    {
                        u.clone()
                    } else {
                        self.omnibox.text.clone()
                    };
                    self.navigate_active_from_string(&raw, window);
                }
                Key::Escape => {
                    self.focus = ActiveFocus::Page;
                    self.suggestions.clear();
                    self.sync_omnibox_from_active_tab();
                    self.needs_redraw = true;
                }
                Key::Down if !self.suggestions.is_empty() => {
                    let n = self.suggestions.len();
                    self.selected_suggestion = Some(match self.selected_suggestion {
                        Some(i) => (i + 1) % n,
                        None => 0,
                    });
                    self.needs_redraw = true;
                }
                Key::Up if !self.suggestions.is_empty() => {
                    let n = self.suggestions.len();
                    self.selected_suggestion = Some(match self.selected_suggestion {
                        Some(0) | None => n - 1,
                        Some(i) => i - 1,
                    });
                    self.needs_redraw = true;
                }
                _ => {
                    if self.omnibox.handle_key(key, mods) {
                        self.update_omnibox_suggestions();
                        self.needs_redraw = true;
                    }
                }
            },
            ActiveFocus::FindBar => match key {
                Key::Enter => {
                    self.cur_tab_mut().step_find_match(!mods.shift);
                    self.needs_redraw = true;
                }
                Key::Escape => {
                    self.show_find = false;
                    self.focus = ActiveFocus::Page;
                    self.cur_tab_mut().search_matches.clear();
                    self.needs_redraw = true;
                }
                _ => {
                    if self.find_input.handle_key(key, mods) {
                        let q = self.find_input.text.clone();
                        self.cur_tab_mut().update_find_query(&q);
                        self.needs_redraw = true;
                    }
                }
            },
            ActiveFocus::ConsoleRepl => match key {
                Key::Enter => {
                    let cmd = self.repl_input.text.trim().to_owned();
                    if !cmd.is_empty() {
                        self.repl_input.set_text("");
                        self.cur_tab_mut().eval_console_repl(&cmd);
                        self.needs_redraw = true;
                    }
                }
                Key::Escape => {
                    self.focus = ActiveFocus::Page;
                    self.needs_redraw = true;
                }
                _ => {
                    if self.repl_input.handle_key(key, mods) {
                        self.needs_redraw = true;
                    }
                }
            },
            ActiveFocus::Page => {
                if key == Key::Escape && self.cur_tab().is_loading() {
                    self.cur_tab_mut().stop_loading();
                    self.needs_redraw = true;
                } else if self.tabs[self.active_tab].handle_key_down(
                    key,
                    code,
                    key_code,
                    mods,
                    &mut self.storage,
                ) {
                    self.sync_omnibox_from_active_tab();
                    window.set_title(&self.window_title());
                    self.needs_redraw = true;
                }
            }
        }
    }

    fn navigate_active_from_string(&mut self, raw: &str, window: &mut PlatformWindow) {
        let target = Url::from_user_input(raw, &self.storage.settings.search_template);
        self.focus = ActiveFocus::Page;
        self.suggestions.clear();
        self.selected_suggestion = None;
        self.show_site_info = false;
        self.tabs[self.active_tab].navigate(target, true, &mut self.storage);
        self.sync_omnibox_from_active_tab();
        window.set_title(&self.window_title());
        self.needs_redraw = true;
    }

    pub fn render_and_present(&mut self, window: &mut PlatformWindow) {
        let (win_w, win_h) = window.size();
        self.painter.resize(win_w, win_h);

        self.chrome_layout = ChromeLayout::compute(
            win_w as f32,
            win_h as f32,
            self.tabs.len(),
            self.active_tab,
            &self.storage.bookmarks,
            if self.focus == ActiveFocus::Omnibox {
                &self.suggestions
            } else {
                &[]
            },
            self.show_find,
            self.show_devtools,
            self.show_site_info,
            self.context_menu.as_ref(),
            &mut self.fonts,
        );

        window.set_caption_drag_region(
            self.chrome_layout.caption_drag_x0,
            self.chrome_layout.caption_drag_x1,
            crate::ui::TAB_BAR_H,
        );

        let vp = self.chrome_layout.webpage_viewport;
        let caret_on = self.caret_is_visible();
        self.tabs[self.active_tab].paint(
            &mut self.painter,
            &mut self.fonts,
            vp,
            caret_on && self.focus == ActiveFocus::Page,
        );
        self.tabs[self.active_tab].needs_repaint = false;

        let anim_phase = self.start_time.elapsed().as_secs_f32();
        let is_maximized = window.is_maximized();
        paint_browser_chrome(
            &mut self.painter,
            &mut self.fonts,
            &mut self.chrome_layout,
            ChromeRenderState {
                tabs: &self.tabs,
                active_tab: self.active_tab,
                storage: &self.storage,
                omnibox: &self.omnibox,
                find_input: &self.find_input,
                repl_input: &self.repl_input,
                focus: self.focus,
                suggestions: &self.suggestions,
                selected_suggestion: self.selected_suggestion,
                show_find: self.show_find,
                show_devtools: self.show_devtools,
                show_site_info: self.show_site_info,
                context_menu: self.context_menu.as_ref(),
                devtools_tab: self.devtools_tab,
                mouse_pos: self.mouse_pos,
                anim_phase,
                caret_visible: caret_on,
                is_maximized,
            },
        );

        window.present(&self.painter.pixels, self.painter.width, self.painter.height);
        self.needs_redraw = false;
    }
}
