//! Window-owned navigation and preferences. No setting is writable through
//! a URL, page script, attribute or renderer message.
use super::*;
use crate::ui::{BrowserCommand as Command, MenuPage as Page};

/// Only the window owns the authorization and coordinates. A renderer can
/// cancel an outstanding gesture, but cannot originate or position a menu.
pub(super) struct PageMenuGesture {
    tab: u32,
    generation: u64,
    url: Url,
    serial: u64,
    release: Option<(f32, f32, Instant)>,
}

impl PageMenuGesture {
    fn valid(&self, app: &BrowserApp) -> bool {
        let tab = app.cur_tab();
        self.tab == tab.id
            && self.generation == tab.nav_generation
            && self.url == tab.url
            && app.window_visible && app.window_focused
            && app.focus == ActiveFocus::Page
            && app.context_menu.is_none() && !app.is_fullscreen()
            && self.release.is_none_or(|(x, y, at)| {
                at.elapsed() < Duration::from_secs(5)
                    && app.chrome_layout.webpage_viewport.contains(x, y)
                    && !app.is_point_in_floating_ui(x, y)
            })
    }
}

impl BrowserApp {
    pub(super) fn update_page_menu_gesture(&mut self, event: &WindowEvent) {
        let Some(gesture) = &self.pending_page_menu else { return };
        let keep = match event {
            WindowEvent::RedrawRequested => true,
            WindowEvent::MouseMove { x, y, .. } => {
                gesture.release.is_none_or(|(px, py, _)| (*x, *y) == (px, py))
            }
            WindowEvent::MouseUp { button: MouseButton::Right, .. } => gesture.release.is_none(),
            _ => false,
        };
        if !keep {
            if gesture.release.is_none() && gesture.tab == self.cur_tab().id {
                self.cur_tab_mut().cancel_pointer_drag();
            }
            self.pending_page_menu = None;
        }
    }

    pub(super) fn begin_page_menu(&mut self) {
        if !self.window_visible || !self.window_focused {
            return;
        }
        // Focus may just have moved from the omnibox in this same event.
        if self.cur_tab().is_remote() {
            let panel = self.show_devtools.then_some(self.devtools_tab);
            self.cur_tab_mut().prepare_panel(true, true, panel);
        }
        self.page_menu_serial = self.page_menu_serial.wrapping_add(1);
        let tab = self.cur_tab();
        self.pending_page_menu = Some(PageMenuGesture {
            tab: tab.id,
            generation: tab.nav_generation,
            url: tab.url.clone(),
            serial: self.page_menu_serial,
            release: None,
        });
    }

    pub(super) fn release_page_menu(&mut self, button: MouseButton, x: f32, y: f32) -> Option<u64> {
        let gesture = self.pending_page_menu.as_ref()?;
        if button != MouseButton::Right || !gesture.valid(self) || gesture.release.is_some() {
            self.pending_page_menu = None;
            return None;
        }
        let gesture = self.pending_page_menu.as_mut()?;
        gesture.release = Some((x, y, Instant::now()));
        Some(gesture.serial)
    }

    pub(super) fn finish_page_menu(&mut self) {
        let reply = self.cur_tab_mut().context_reply.take();
        let Some(gesture) = &self.pending_page_menu else { return };
        if !gesture.valid(self) {
            self.pending_page_menu = None;
            return;
        }
        if let Some((x, y, _)) = gesture.release
            && let Some(reply) = reply
            && reply.serial == gesture.serial
        {
            self.pending_page_menu = None;
            if reply.allowed {
                self.open_context_menu(x, y, Some(reply));
            }
        }
    }

    pub(super) fn open_menu(&mut self, page: Page, selected: Option<usize>) {
        self.show_site_info = false;
        self.suggestions.clear();
        self.selected_suggestion = None;
        let mut menu = if page == Page::Profiles {
            ContextMenu::profiles(
                self.profile_manager.list(),
                &self.storage.profile_id,
                self.storage.incognito,
                selected,
            )
        } else {
            ContextMenu::browser(
                page,
                &self.storage,
                self.cur_tab().zoom,
                selected,
            )
        };
        if page == Page::Language {
            let active_idx = crate::i18n::Language::ALL
                .iter()
                .position(|&l| l == self.storage.settings.language)
                .map_or(1, |i| i + 1);
            menu.ensure_index_visible(
                selected.unwrap_or(active_idx),
                self.painter.height as f32,
            );
        } else {
            menu.ensure_selected_visible(self.painter.height as f32);
        }
        if !self.settings_saved && page == Page::Preferences {
            menu.hints[0] = (
                self.storage.settings.language.strings().menu_save_failed.into(),
                false,
            );
        }
        self.context_menu = Some(menu);
        // A second click before paint must not activate an old row at the
        // same position in the next panel.
        self.chrome_layout.context_menu_rows.clear();
        self.chrome_layout.context_menu_indices.clear();
        self.needs_redraw = true;
    }

    pub(super) fn update_preferences(&mut self, refresh_home: bool) {
        self.settings_saved = self.storage.save_settings();
        for tab in &mut self.tabs {
            if tab.url.scheme == "about"
                && (tab.url.opaque.as_deref() == Some("settings")
                    || refresh_home && tab.url.opaque.as_deref() == Some("home"))
            {
                tab.reload(&mut self.storage);
            }
        }
        self.needs_redraw = true;
    }

    pub(super) fn run_browser_command(&mut self, cmd: Command, window: &mut PlatformWindow) {
        let keyboard = self.context_menu.as_ref().and_then(|m| m.selected);
        self.context_menu = None;
        let mut reopen = None;
        match cmd {
            Command::Show(page) => {
                let target = match page {
                    Page::Main => 0,
                    Page::Language => crate::i18n::Language::ALL
                        .iter()
                        .position(|&l| l == self.storage.settings.language)
                        .map_or(1, |i| i + 1),
                    Page::ReducedMotion => crate::storage::ReducedMotionPreference::ALL
                        .iter()
                        .position(|&p| p == self.storage.settings.reduced_motion)
                        .map_or(1, |i| i + 1),
                    _ => 1,
                };
                self.open_menu(page, keyboard.map(|_| target));
            }
            Command::NewTab => self.open_home_tab(),
            Command::NewIncognitoWindow => {
                self.launch_incognito_window();
            }
            Command::SwitchProfile(idx) => {
                if let Some(info) = self.profile_manager.list().get(idx).cloned() {
                    self.switch_profile(&info.id);
                    window.set_title(&self.window_title());
                }
            }
            Command::CreateProfile => {
                let n = self.profile_manager.list().len() + 1;
                if let Ok(info) = self.profile_manager.create_profile(&format!("Profile {n}")) {
                    self.switch_profile(&info.id);
                    window.set_title(&self.window_title());
                }
            }
            Command::ExportBookmarks => {
                if !self.storage.incognito {
                    let html = self.storage.export_bookmarks_netscape_html();
                    let _ = std::fs::create_dir_all(self.storage.downloads_dir());
                    let _ = std::fs::write(
                        self.storage.downloads_dir().join("bookmarks.html"),
                        html.as_bytes(),
                    );
                }
            }
            Command::Library(url) => {
                if let Ok(url) = Url::parse(url) {
                    self.open_new_tab(url, true);
                }
            }
            Command::Find => {
                self.show_find = true;
                self.focus = ActiveFocus::FindBar;
                self.find_input.select_all();
                let query = self.find_input.text.clone();
                self.cur_tab_mut().update_find_query(&query);
            }
            Command::DeveloperTools => self.toggle_devtools(),
            Command::Theme => {
                self.toggle_theme(window);
                reopen = Some(Page::Preferences);
            }
            Command::BookmarkBar => {
                self.storage.settings.show_bookmark_bar = !self.storage.settings.show_bookmark_bar;
                self.update_preferences(false);
                reopen = Some(Page::Preferences);
            }
            Command::JavaScript => {
                self.storage.settings.js_enabled = !self.storage.settings.js_enabled;
                self.update_preferences(false);
                reopen = Some(Page::Preferences);
            }
            Command::Provider(index) => {
                if self.storage.settings.select_engine(index) {
                    self.update_preferences(true);
                }
                self.open_menu(Page::Preferences, keyboard.map(|_| 1));
            }
            Command::Language(lang) => {
                self.set_language(lang, window);
                self.open_menu(Page::Preferences, keyboard.map(|_| 5));
            }
            Command::ReducedMotion(pref) => {
                self.set_reduced_motion(pref);
                self.open_menu(Page::Preferences, keyboard.map(|_| 6));
            }
            Command::ToggleHomeMotion => {
                let settings = &mut self.storage.settings;
                settings.allow_home_motion = !settings.allow_home_motion;
                self.update_preferences(true);
                reopen = Some(Page::ReducedMotion);
            }
            Command::Zoom(delta) => {
                let z = if delta == 0 {
                    1.
                } else {
                    self.cur_tab().zoom + f32::from(delta) * 0.1
                };
                self.cur_tab_mut().set_zoom(z);
                reopen = Some(Page::Zoom);
            }
            Command::DefaultZoom => {
                self.storage.settings.default_zoom = self.cur_tab().zoom;
                self.update_preferences(false);
                reopen = Some(Page::Zoom);
            }
        }
        if let Some(page) = reopen {
            self.open_menu(page, keyboard);
        }
        self.needs_redraw = true;
        window.set_title(&self.window_title());
    }

    pub(super) fn consume_menu_key(
        &mut self,
        key: Key,
        mods: Modifiers,
        repeat: bool,
        window: &mut PlatformWindow,
    ) -> bool {
        let main = (!mods.ctrl && !mods.shift && !mods.alt && key == Key::F10)
            || (mods.alt && !mods.ctrl && !mods.shift && key == Key::Char('f'));
        let prefs = mods.ctrl && !mods.alt && key == Key::Char(',');
        if main || prefs {
            if !repeat {
                let page = if main { Page::Main } else { Page::Preferences };
                if self
                    .context_menu
                    .as_ref()
                    .is_some_and(|m| m.page == Some(page))
                {
                    self.context_menu = None;
                    self.needs_redraw = true;
                } else {
                    self.open_menu(page, Some(if main { 0 } else { 1 }));
                }
            }
            return true;
        }
        let Some(menu) = self.context_menu.as_mut() else {
            return false;
        };
        self.needs_redraw = true;
        let len = menu.items.len();
        if len == 0 || key == Key::Escape {
            self.context_menu = None;
            return true;
        }
        // Windows sends the modifier itself before a chord such as
        // Ctrl+, or Alt+F. Keep the menu open until the actual shortcut.
        if matches!(key, Key::Unknown(0x10..=0x12 | 0xA0..=0xA5)) {
            return true;
        }
        // Normal browser shortcuts still work with a menu open.
        if mods.ctrl || mods.alt {
            self.context_menu = None;
            return false;
        }
        let selected = menu.selected;
        let prev_scroll = menu.scroll;
        let win_h = self.painter.height as f32;
        let mut scroll_changed = false;
        match key {
            Key::Up | Key::Down | Key::Tab => {
                let backwards = key == Key::Up || key == Key::Tab && mods.shift;
                menu.selected = Some(if backwards {
                    (selected.unwrap_or(0) + len - 1) % len
                } else {
                    selected.map_or(0, |i| (i + 1) % len)
                });
                menu.ensure_selected_visible(win_h);
                scroll_changed = menu.scroll != prev_scroll;
            }
            Key::PageUp => {
                let cur = selected.unwrap_or(0);
                menu.selected = Some(cur.saturating_sub(8));
                menu.ensure_selected_visible(win_h);
                scroll_changed = menu.scroll != prev_scroll;
            }
            Key::PageDown => {
                let cur = selected.unwrap_or(0);
                menu.selected = Some((cur + 8).min(len - 1));
                menu.ensure_selected_visible(win_h);
                scroll_changed = menu.scroll != prev_scroll;
            }
            Key::Home => {
                menu.selected = Some(0);
                menu.ensure_selected_visible(win_h);
                scroll_changed = menu.scroll != prev_scroll;
            }
            Key::End => {
                menu.selected = Some(len - 1);
                menu.ensure_selected_visible(win_h);
                scroll_changed = menu.scroll != prev_scroll;
            }
            Key::Left if !repeat => match menu.page {
                Some(Page::Provider) => self.open_menu(Page::Preferences, Some(1)),
                Some(Page::Language) => self.open_menu(Page::Preferences, Some(5)),
                Some(Page::ReducedMotion) => self.open_menu(Page::Preferences, Some(6)),
                Some(Page::Profiles) => self.open_menu(Page::Main, None),
                Some(Page::Preferences) => self.open_menu(Page::Main, Some(6)),
                Some(Page::Zoom) => self.open_menu(Page::Main, Some(5)),
                _ => self.context_menu = None,
            },
            Key::Enter | Key::Space | Key::Right if !repeat => {
                let Some((_, act)) = selected.and_then(|i| menu.items.get(i)) else {
                    return true;
                };
                if key != Key::Right || matches!(act, ContextMenuAction::Browser(Command::Show(_)))
                {
                    let action = act.clone();
                    if !matches!(action, ContextMenuAction::Browser(_)) {
                        self.context_menu = None;
                    }
                    self.run_context_menu_action(action, window);
                }
            }
            _ => {}
        }
        if scroll_changed {
            self.chrome_layout.context_menu_rows.clear();
            self.chrome_layout.context_menu_indices.clear();
            self.top_chrome_dirty = true;
        }
        true
    }

    pub(super) fn menu_pointer(
        &mut self,
        button: MouseButton,
        x: f32,
        y: f32,
        window: &mut PlatformWindow,
    ) -> bool {
        let Some(_) = self.context_menu else {
            return false;
        };
        let action = self
            .chrome_layout
            .context_menu_rows
            .iter()
            .find(|(r, _)| r.contains(x, y) && button == MouseButton::Left)
            .map(|(_, a)| a.clone());
        self.context_menu = None;
        self.needs_redraw = true;
        if let Some(action) = action {
            self.run_context_menu_action(action, window);
        }
        true
    }
}
