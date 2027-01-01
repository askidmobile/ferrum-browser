//! Popup menus are painted by the window, outside the document surface.
use super::*;
use crate::assets::FONT_UI;
use crate::i18n::Language;
use crate::storage::{ENGINES, ReducedMotionPreference, engine_display_name};
use ferrum_net::Url;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuPage {
    Main,
    Preferences,
    Provider,
    Language,
    ReducedMotion,
    Zoom,
    Profiles,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserCommand {
    Show(MenuPage),
    NewTab,
    NewIncognitoWindow,
    SwitchProfile(usize),
    CreateProfile,
    ExportBookmarks,
    Library(&'static str),
    Find,
    DeveloperTools,
    Theme,
    BookmarkBar,
    JavaScript,
    Provider(usize),
    Language(Language),
    ReducedMotion(ReducedMotionPreference),
    ToggleHomeMotion,
    Zoom(i8),
    DefaultZoom,
}

fn max_visible_rows(menu: &ContextMenu, h: f32) -> usize {
    match menu.page {
        None | Some(MenuPage::Main) => menu.items.len().max(1),
        Some(MenuPage::Language) => (((h - 106.) / 32.).floor() as usize).clamp(4, 14),
        Some(_) => (((h - 94.) / 24.).floor() as usize).max(4),
    }
}

fn body_slots(menu: &ContextMenu, h: f32) -> usize {
    max_visible_rows(menu, h).saturating_sub(1).max(1)
}

impl ContextMenu {
    pub(crate) fn browser(
        page: MenuPage,
        profile: &BrowserStorage,
        zoom: f32,
        selected: Option<usize>,
    ) -> Self {
        use BrowserCommand as Act;
        use MenuPage as Page;
        let settings = &profile.settings;
        let lang = settings.language;
        let s = lang.strings();
        let mut menu = Self {
            x: 0.,
            y: 0.,
            items: Vec::new(),
            page: Some(page),
            selected,
            hints: Vec::new(),
            scroll: 0,
        };
        let mut add = |label: &str, hint: &str, accent: bool, cmd| {
            menu.items
                .push((label.to_owned(), ContextMenuAction::Browser(cmd)));
            menu.hints.push((hint.to_owned(), accent));
        };
        let pct = format!("{:.0}%", zoom * 100.);
        let state = |v| if v { s.menu_state_on } else { s.menu_state_off };
        match page {
            Page::Main => {
                add(s.new_tab, "Ctrl+T", false, Act::NewTab);
                add(s.bookmarks, "Ctrl+Shift+O", false, Act::Library("about:bookmarks"));
                add(s.history, "Ctrl+H", false, Act::Library("about:history"));
                add(s.downloads, "Ctrl+J", false, Act::Library("about:downloads"));
                add(s.find_in_page, "Ctrl+F", false, Act::Find);
                add(s.menu_zoom, &pct, false, Act::Show(Page::Zoom));
                add(s.settings, "Ctrl+,", false, Act::Show(Page::Preferences));
                add(s.site_data, "", false, Act::Library("about:cache"));
                add(s.devtools, "F12", false, Act::DeveloperTools);
                // Appended last: submenus return to Main by index.
                add(s.help_title, "F1", false, Act::Library("about:help"));
                add(s.about_title, "", false, Act::Library("about:ferrum"));
            }
            Page::Preferences => {
                add(s.menu_main, "", false, Act::Show(Page::Main));
                add(s.menu_search, settings.engine_name(lang), false, Act::Show(Page::Provider));
                add(
                    s.theme,
                    if settings.dark_mode {
                        s.theme_dark
                    } else {
                        s.theme_light
                    },
                    false,
                    Act::Theme,
                );
                add(
                    s.bookmark_bar,
                    state(settings.show_bookmark_bar),
                    settings.show_bookmark_bar,
                    Act::BookmarkBar,
                );
                add(
                    s.js_in_new_tabs,
                    state(settings.js_enabled),
                    settings.js_enabled,
                    Act::JavaScript,
                );
                // Placed at index 5 so indices 0..=4 keep existing keyboard positions.
                add(s.menu_language, lang.native_name(), false, Act::Show(Page::Language));
                add(
                    s.reduced_motion,
                    settings.reduced_motion.label(s),
                    false,
                    Act::Show(Page::ReducedMotion),
                );
                add(s.menu_zoom, &pct, false, Act::Show(Page::Zoom));
                add(s.site_data, "", false, Act::Library("about:cache"));
                add(s.menu_settings_page, "", false, Act::Library("about:settings"));
                add(
                    if profile.incognito {
                        "Incognito (active)"
                    } else {
                        "New Incognito Window"
                    },
                    "Ctrl+Shift+N",
                    profile.incognito,
                    Act::NewIncognitoWindow,
                );
                add(
                    "Profiles",
                    if profile.incognito {
                        "Incognito"
                    } else {
                        profile.profile_id.as_str()
                    },
                    false,
                    Act::Show(Page::Profiles),
                );
                add("Export Bookmarks (HTML)", "", false, Act::ExportBookmarks);
            }
            Page::Profiles => {
                add(s.menu_main, "", false, Act::Show(Page::Main));
                add(
                    &format!("Active: {}", profile.profile_id.as_str()),
                    if profile.incognito { "Incognito" } else { s.menu_selected },
                    !profile.incognito,
                    Act::SwitchProfile(0),
                );
                add("New Profile (+)", "", false, Act::CreateProfile);
                add(
                    "New Incognito Window",
                    "Ctrl+Shift+N",
                    profile.incognito,
                    Act::NewIncognitoWindow,
                );
            }
            Page::Provider => {
                add(s.settings, "", false, Act::Show(Page::Preferences));
                for (i, (_, template)) in ENGINES.iter().enumerate() {
                    let active = *template == settings.search_template;
                    add(
                        engine_display_name(i, lang),
                        if active { s.menu_selected } else { "" },
                        active,
                        Act::Provider(i),
                    );
                }
                if let Some(template) = settings.custom_engine() {
                    let name = Url::parse_search_template(template)
                        .map(|u| u.host)
                        .unwrap_or_else(|| s.engine_custom.to_owned());
                    let active = template == settings.search_template;
                    add(
                        &name,
                        if active { s.menu_selected } else { "" },
                        active,
                        Act::Provider(ENGINES.len()),
                    );
                }
            }
            Page::Language => {
                add(s.settings, lang.native_name(), false, Act::Show(Page::Preferences));
                for candidate in Language::ALL {
                    let active = candidate == lang;
                    add(
                        candidate.native_name(),
                        if active { s.menu_selected } else { "" },
                        active,
                        Act::Language(candidate),
                    );
                }
            }
            Page::ReducedMotion => {
                add(
                    s.settings,
                    settings.reduced_motion.label(s),
                    false,
                    Act::Show(Page::Preferences),
                );
                for candidate in ReducedMotionPreference::ALL {
                    let active = candidate == settings.reduced_motion;
                    add(
                        candidate.label(s),
                        if active { s.menu_selected } else { "" },
                        active,
                        Act::ReducedMotion(candidate),
                    );
                }
                if settings.reduced_motion == ReducedMotionPreference::Auto {
                    add(
                        s.new_tab,
                        if settings.allow_home_motion {
                            s.reduced_motion_off
                        } else {
                            s.reduced_motion_auto
                        },
                        settings.allow_home_motion,
                        Act::ToggleHomeMotion,
                    );
                }
            }
            Page::Zoom => {
                add(s.menu_main, &pct, false, Act::Show(Page::Main));
                add(s.menu_zoom_in, "Ctrl++", false, Act::Zoom(1));
                add(s.menu_zoom_out, "Ctrl+−", false, Act::Zoom(-1));
                add(s.menu_zoom_reset, "Ctrl+0", false, Act::Zoom(0));
                let is_default = (settings.default_zoom - zoom).abs() < 0.001;
                add(
                    &s.zoom_default_label(&pct),
                    if is_default { s.menu_state_on } else { "" },
                    is_default,
                    Act::DefaultZoom,
                );
            }
        }
        menu
    }

    pub(crate) fn profiles(
        profiles: &[crate::profile::ProfileInfo],
        active_id: &crate::profile::ProfileId,
        incognito: bool,
        selected: Option<usize>,
    ) -> Self {
        use BrowserCommand as Act;
        let mut menu = Self {
            x: 0.,
            y: 0.,
            items: Vec::new(),
            page: Some(MenuPage::Profiles),
            selected,
            hints: Vec::new(),
            scroll: 0,
        };
        menu.items.push((
            String::from("Preferences"),
            ContextMenuAction::Browser(Act::Show(MenuPage::Preferences)),
        ));
        menu.hints.push((String::new(), false));
        for (i, p) in profiles.iter().enumerate() {
            let active = !incognito && p.id == *active_id;
            menu.items.push((
                p.display_name.clone(),
                ContextMenuAction::Browser(Act::SwitchProfile(i)),
            ));
            menu.hints.push((
                if active { String::from("●") } else { String::new() },
                active,
            ));
        }
        menu.items.push((
            String::from("New Profile (+)"),
            ContextMenuAction::Browser(Act::CreateProfile),
        ));
        menu.hints.push((String::new(), false));
        menu.items.push((
            String::from("New Incognito Window"),
            ContextMenuAction::Browser(Act::NewIncognitoWindow),
        ));
        menu.hints.push((String::from("Ctrl+Shift+N"), incognito));
        menu
    }

    pub(crate) fn is_scrollable(&self, win_h: f32) -> bool {
        self.page.is_some() && self.items.len() > max_visible_rows(self, win_h)
    }

    pub(crate) fn max_scroll(&self, win_h: f32) -> usize {
        if !self.is_scrollable(win_h) {
            return 0;
        }
        let body_len = self.items.len().saturating_sub(1);
        body_len.saturating_sub(body_slots(self, win_h))
    }

    pub(crate) fn scroll_by(&mut self, delta: i32, win_h: f32) {
        let max = self.max_scroll(win_h);
        if max == 0 {
            self.scroll = 0;
            return;
        }
        if delta < 0 {
            self.scroll = self.scroll.saturating_sub(delta.unsigned_abs() as usize);
        } else {
            self.scroll = (self.scroll + delta as usize).min(max);
        }
    }

    pub(crate) fn ensure_index_visible(&mut self, index: usize, win_h: f32) {
        if !self.is_scrollable(win_h) || index == 0 {
            self.scroll = self.scroll.min(self.max_scroll(win_h));
            return;
        }
        let slots = body_slots(self, win_h);
        let body_idx = index - 1;
        if body_idx < self.scroll {
            self.scroll = body_idx;
        } else if body_idx >= self.scroll + slots {
            self.scroll = body_idx + 1 - slots;
        }
        self.scroll = self.scroll.min(self.max_scroll(win_h));
    }

    pub(crate) fn ensure_selected_visible(&mut self, win_h: f32) {
        if let Some(sel) = self.selected {
            self.ensure_index_visible(sel, win_h);
        } else {
            self.scroll = self.scroll.min(self.max_scroll(win_h));
        }
    }
}

pub(super) fn layout(
    cl: &mut ChromeLayout,
    menu: &ContextMenu,
    w: f32,
    h: f32,
    fonts: &mut FontSystem,
) {
    let native = menu.page.is_some();
    let scrollable = menu.is_scrollable(h);
    let mut desired = if native { 312f32 } else { 248f32 };
    for (i, (label, action)) in menu.items.iter().enumerate() {
        let lw = fonts.measure_text(label, FONT_UI, 13.5, 600, false, 0.);
        let hw = menu
            .hints
            .get(i)
            .filter(|(v, _)| !v.is_empty())
            .map_or(0., |(v, _)| {
                fonts.measure_text(v, FONT_UI, 12.5, 500, false, 0.) + 16.
            });
        let back = i == 0 && matches!(menu.page, Some(page) if page != MenuPage::Main);
        let next = !back && matches!(action, ContextMenuAction::Browser(BrowserCommand::Show(_)));
        let pad = (if back { 30. } else { 13. })
            + (if next { 31. } else { 13. })
            + (if scrollable { 14. } else { 0. })
            + 18.;
        desired = desired.max(lw + hw + pad);
    }
    let cap = if native { 420f32 } else { 360f32 };
    let width = desired.min(cap).min((w - 12.).max(1.));

    let indices: Vec<usize> = if scrollable {
        let slots = body_slots(menu, h);
        let max_scroll = menu.max_scroll(h);
        let start = 1 + menu.scroll.min(max_scroll);
        let end = (start + slots).min(menu.items.len());
        std::iter::once(0).chain(start..end).collect()
    } else {
        (0..menu.items.len()).collect()
    };

    let count = indices.len().max(1) as f32;
    let row = if scrollable {
        ((h - 106.) / count).clamp(26., 34.)
    } else {
        ((h - 94.) / count).clamp(24., if native { 36. } else { 31. })
    };
    let divider_gap = if scrollable { 5. } else { 0. };
    let height = count * row + 12. + divider_gap;
    let x = if native { w - width - 9. } else { menu.x };
    let y = if native {
        cl.menu_btn.bottom() + 4.
    } else {
        menu.y
    };
    let left = x.clamp(4., (w - width - 5.).max(4.));
    let top = y.clamp(4., (h - height - 6.).max(4.));
    cl.context_menu_rect = Rect {
        x: left,
        y: top,
        width,
        height,
    };
    let row_w = width - 12. - if scrollable { 8. } else { 0. };
    cl.context_menu_rows.clear();
    cl.context_menu_indices.clear();
    for (slot, item_idx) in indices.into_iter().enumerate() {
        let Some((_, action)) = menu.items.get(item_idx) else {
            continue;
        };
        let extra_y = if scrollable && slot > 0 { divider_gap } else { 0. };
        let r = Rect {
            x: left + 6.,
            y: top + 6. + slot as f32 * row + extra_y,
            width: if scrollable && slot == 0 {
                width - 12.
            } else {
                row_w
            },
            height: row,
        };
        cl.context_menu_rows.push((r, action.clone()));
        cl.context_menu_indices.push(item_idx);
    }
}

pub(super) fn paint(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    menu: &ContextMenu,
    layout: &ChromeLayout,
    pal: &UiPalette,
    pointer: (f32, f32),
) {
    let panel = layout.context_menu_rect;
    let (x, y, w, h) = (panel.x, panel.y, panel.width, panel.height);
    painter.draw_box_shadow(x, y, w, h, [12.; 4], 0., 8., 24., 0., [0, 12, 32, 56]);
    painter.fill_rounded_rect(x, y, w, h, [12.; 4], pal.panel_bg);
    painter.stroke_rounded_border(x, y, w, h, [12.; 4], [1.; 4], [pal.border; 4]);

    let scrollable = menu.items.len() > layout.context_menu_rows.len();
    for (slot, (r, action)) in layout.context_menu_rows.iter().enumerate() {
        let item_idx = layout
            .context_menu_indices
            .get(slot)
            .copied()
            .unwrap_or(slot);
        let Some((label, _)) = menu.items.get(item_idx) else {
            continue;
        };
        let highlight = menu
            .selected
            .map_or_else(|| r.contains(pointer.0, pointer.1), |n| n == item_idx);
        if highlight {
            painter.fill_rounded_rect(r.x, r.y, r.width, r.height, [7.; 4], pal.btn_hover);
        }
        let back = item_idx == 0 && matches!(menu.page, Some(page) if page != MenuPage::Main);
        let next = !back && matches!(action, ContextMenuAction::Browser(BrowserCommand::Show(_)));
        let mid = r.y + r.height * 0.5;
        if back || next {
            let d = if back {
                "M15 5 L8 12 L15 19"
            } else {
                "M9 5 L16 12 L9 19"
            };
            let cx = if back { r.x + 8. } else { r.right() - 23. };
            painter.stroke_svg_icon(d, cx, mid - 8., 16., 24., 1.8, pal.muted);
        }
        let mut right = r.right() - if next { 31. } else { 13. };
        let left = r.x + if back { 30. } else { 13. };
        if let Some((hint, accent)) = menu.hints.get(item_idx).filter(|(v, _)| !v.is_empty()) {
            let width = fonts.measure_text(hint, FONT_UI, 12.5, 500, false, 0.);
            painter.draw_text(
                fonts,
                right - width,
                mid + 4.3,
                hint,
                FONT_UI,
                12.5,
                500,
                false,
                0.,
                if *accent { pal.link } else { pal.muted },
            );
            right -= width + 8.;
        }
        painter.push_clip(left, r.y, (right - left).max(1.), r.height);
        painter.draw_text(
            fonts,
            left,
            mid + 4.7,
            label,
            FONT_UI,
            13.5,
            if back || highlight { 600 } else { 400 },
            false,
            0.,
            pal.text,
        );
        painter.pop_clip();

        if scrollable && slot == 0 {
            painter.fill_rect(x + 10., r.bottom() + 2., w - 20., 1., pal.row_line);
        }
    }

    if scrollable && layout.context_menu_rows.len() > 1 {
        let first_body = layout.context_menu_rows[1].0;
        let last_body = layout.context_menu_rows[layout.context_menu_rows.len() - 1].0;
        let track_top = first_body.y + 2.;
        let track_h = (last_body.bottom() - first_body.y - 4.).max(12.);
        let total_body = menu.items.len().saturating_sub(1).max(1) as f32;
        let shown_body = (layout.context_menu_rows.len() - 1) as f32;
        let max_scroll = (total_body - shown_body).max(1.);
        let frac = (menu.scroll as f32 / max_scroll).clamp(0., 1.);
        let thumb_h = (track_h * (shown_body / total_body)).clamp(20., track_h);
        let thumb_y = track_top + frac * (track_h - thumb_h);
        painter.fill_rounded_rect(x + w - 8., thumb_y, 4., thumb_h, [2.; 4], pal.border);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::BrowserStorage;

    #[test]
    fn main_menu_ends_with_help_and_about_after_the_indexed_entries() {
        let profile = BrowserStorage::in_memory();
        let menu = ContextMenu::browser(MenuPage::Main, &profile, 1., None);
        // Submenus return to the Zoom (5) and Settings (6) rows by index.
        assert_eq!(
            menu.items[5].1,
            ContextMenuAction::Browser(BrowserCommand::Show(MenuPage::Zoom))
        );
        assert_eq!(
            menu.items[6].1,
            ContextMenuAction::Browser(BrowserCommand::Show(MenuPage::Preferences))
        );
        assert_eq!(
            menu.items[9].1,
            ContextMenuAction::Browser(BrowserCommand::Library("about:help"))
        );
        assert_eq!(
            menu.items[10].1,
            ContextMenuAction::Browser(BrowserCommand::Library("about:ferrum"))
        );
        assert_eq!(menu.items[9].0, Language::En.strings().help_title);
        assert_eq!(menu.items[10].0, Language::En.strings().about_title);
        assert_eq!(menu.hints[9], ("F1".to_owned(), false));
        assert_eq!(menu.hints[10], (String::new(), false));
        assert_eq!(menu.items.len(), 11);
        assert_eq!(menu.hints.len(), menu.items.len());
    }
}
