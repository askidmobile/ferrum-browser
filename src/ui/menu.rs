//! Popup menus are painted by the window, outside the document surface.
use super::*;
use crate::assets::FONT_UI;
use crate::storage::ENGINES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuPage {
    Main,
    Preferences,
    Provider,
    Zoom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserCommand {
    Show(MenuPage),
    NewTab,
    Library(&'static str),
    Find,
    DeveloperTools,
    Theme,
    BookmarkBar,
    JavaScript,
    Provider(usize),
    Zoom(i8),
    DefaultZoom,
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
        let mut menu = Self {
            x: 0.,
            y: 0.,
            items: Vec::new(),
            page: Some(page),
            selected,
            hints: Vec::new(),
        };
        let mut add = |label: &str, hint: &str, cmd| {
            menu.items
                .push((label.to_owned(), ContextMenuAction::Browser(cmd)));
            menu.hints.push(hint.to_owned());
        };
        let pct = format!("{:.0}%", zoom * 100.);
        let state = |v| if v { "Вкл" } else { "Выкл" };
        match page {
            Page::Main => {
                add("Новая вкладка", "Ctrl+T", Act::NewTab);
                add("Закладки", "Ctrl+Shift+O", Act::Library("about:bookmarks"));
                add("История", "Ctrl+H", Act::Library("about:history"));
                add("Загрузки", "Ctrl+J", Act::Library("about:downloads"));
                add("Найти на странице", "Ctrl+F", Act::Find);
                add("Масштаб", &pct, Act::Show(Page::Zoom));
                add("Настройки", "Ctrl+,", Act::Show(Page::Preferences));
                add("Данные сайтов", "", Act::Library("about:cache"));
                add("Инструменты разработчика", "F12", Act::DeveloperTools);
            }
            Page::Preferences => {
                add("Главное меню", "", Act::Show(Page::Main));
                add("Поиск", settings.engine_name(), Act::Show(Page::Provider));
                add(
                    "Тема",
                    if settings.dark_mode {
                        "Тёмная"
                    } else {
                        "Светлая"
                    },
                    Act::Theme,
                );
                add(
                    "Панель закладок",
                    state(settings.show_bookmark_bar),
                    Act::BookmarkBar,
                );
                add(
                    "JavaScript в новых вкладках",
                    state(settings.js_enabled),
                    Act::JavaScript,
                );
                add("Масштаб", &pct, Act::Show(Page::Zoom));
                add("Данные сайтов", "", Act::Library("about:cache"));
                add("Страница настроек", "", Act::Library("about:settings"));
            }
            Page::Provider => {
                add("Настройки", "", Act::Show(Page::Preferences));
                let selected = |template: &str| {
                    if template == settings.search_template {
                        "Выбран"
                    } else {
                        ""
                    }
                };
                for (i, (name, template)) in ENGINES.iter().enumerate() {
                    add(name, selected(template), Act::Provider(i));
                }
                if let Some(template) = settings.custom_engine() {
                    let name = Url::parse_search_template(template)
                        .map(|u| u.host)
                        .unwrap_or_else(|| "Свой поиск".to_owned());
                    add(&name, selected(template), Act::Provider(ENGINES.len()));
                }
            }
            Page::Zoom => {
                add("Главное меню", &pct, Act::Show(Page::Main));
                add("Увеличить", "Ctrl++", Act::Zoom(1));
                add("Уменьшить", "Ctrl+−", Act::Zoom(-1));
                add("Сбросить до 100%", "Ctrl+0", Act::Zoom(0));
                add(
                    &format!("Открывать вкладки при {pct}"),
                    if (settings.default_zoom - zoom).abs() < 0.001 {
                        "Вкл"
                    } else {
                        ""
                    },
                    Act::DefaultZoom,
                );
            }
        }
        menu
    }
}

use ferrum_net::Url;
pub(super) fn layout(cl: &mut ChromeLayout, menu: &ContextMenu, w: f32, h: f32) {
    let native = menu.page.is_some();
    let width = (if native { 312f32 } else { 248f32 }).min((w - 12.).max(1.));
    let count = menu.items.len().max(1) as f32;
    let row = ((h - 94.) / count).clamp(24., if native { 36. } else { 31. });
    let height = count * row + 12.;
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
    for (i, (_, action)) in menu.items.iter().enumerate() {
        let r = Rect {
            x: left + 6.,
            y: top + 6. + i as f32 * row,
            width: width - 12.,
            height: row,
        };
        cl.context_menu_rows.push((r, action.clone()));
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
    for (i, (r, action)) in layout.context_menu_rows.iter().enumerate() {
        let Some((label, _)) = menu.items.get(i) else {
            continue;
        };
        let highlight = menu
            .selected
            .map_or_else(|| r.contains(pointer.0, pointer.1), |n| n == i);
        if highlight {
            painter.fill_rounded_rect(r.x, r.y, r.width, r.height, [7.; 4], pal.btn_hover);
        }
        let back = i == 0 && matches!(menu.page,Some(page) if page!=MenuPage::Main);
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
        if let Some(hint) = menu.hints.get(i).filter(|v| !v.is_empty()) {
            let accent = matches!(hint.as_str(), "Вкл" | "Выбран");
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
                if accent { pal.accent } else { pal.muted },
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
    }
}
