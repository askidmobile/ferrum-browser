//! Window-owned navigation and preferences. No setting is writable through
//! a URL, page script, attribute or renderer message.
use super::*;
use crate::ui::{BrowserCommand as Command, MenuPage as Page};

impl BrowserApp {
    pub(super) fn open_menu(&mut self, page: Page, selected: Option<usize>) {
        self.show_site_info = false;
        self.suggestions.clear();
        self.selected_suggestion = None;
        self.context_menu = Some(ContextMenu::browser(
            page,
            &self.storage,
            self.cur_tab().zoom,
            selected,
        ));
        if !self.settings_saved && page == Page::Preferences
            && let Some(menu) = &mut self.context_menu
        {
            menu.hints[0] = "Не удалось сохранить".into();
        }
        // A second click before paint must not activate an old row at the
        // same position in the next panel.
        self.chrome_layout.context_menu_rows.clear();
        self.needs_redraw = true;
    }

    fn update_preferences(&mut self, refresh_home: bool) {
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
                self.open_menu(
                    page,
                    keyboard.map(|_| if page == Page::Main { 0 } else { 1 }),
                );
            }
            Command::NewTab => self.open_home_tab(),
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
        match key {
            Key::Up | Key::Down | Key::Tab => {
                let backwards = key == Key::Up || key == Key::Tab && mods.shift;
                menu.selected = Some(if backwards {
                    (selected.unwrap_or(0) + len - 1) % len
                } else {
                    selected.map_or(0, |i| (i + 1) % len)
                });
            }
            Key::Home => menu.selected = Some(0),
            Key::End => menu.selected = Some(len - 1),
            Key::Left if !repeat => match menu.page {
                Some(Page::Provider) => self.open_menu(Page::Preferences, Some(1)),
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
