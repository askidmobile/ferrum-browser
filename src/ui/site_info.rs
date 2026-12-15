//! Native browser surface. The page cannot supply button labels, a site
//! name, a confirmation action or a target for data removal.
use super::*;
use crate::assets::{FONT_HEADING, FONT_UI};
use ferrum_net::{HttpClient, SiteDataScope, Url};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Removal {
    CookiesAndStorage,
    Cache,
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Screen {
    #[default]
    Info,
    Confirm(Removal),
    Busy,
    Done(Removal),
    Failed,
}

#[derive(Default)]
struct Stats {
    cookies: usize,
    local: usize,
    databases: usize,
    cache_api: usize,
    files: usize,
    memory: usize,
    disk: usize,
}
pub(crate) struct Panel {
    tab: u32,
    url: Url,
    pub scope: Option<SiteDataScope>,
    pub screen: Screen,
    pub painted: bool,
    stats: Stats,
}
impl Panel {
    pub fn open(tab: &Tab, http: &HttpClient, storage: &BrowserStorage, busy: bool) -> Self {
        let url = tab.url.clone();
        let global = url.scheme == "about"
            && url
                .opaque
                .as_deref()
                .is_some_and(|p| matches!(p, "settings" | "cache"));
        let scope = if global {
            Some(SiteDataScope::all())
        } else {
            SiteDataScope::site(&url)
        };
        let mut state = Self {
            tab: tab.id,
            url,
            scope,
            screen: Screen::Info,
            painted: false,
            stats: Stats::default(),
        };
        if busy {
            state.screen = Screen::Busy
        } else {
            state.refresh(http, storage)
        }
        state
    }
    pub fn valid(&self, tab: &Tab) -> bool {
        tab.id == self.tab && tab.url == self.url
    }
    pub fn refresh(&mut self, http: &HttpClient, storage: &BrowserStorage) {
        if let Some(scope) = &self.scope {
            let (memory, disk) = http.cache.scope_bytes(scope);
            let (databases, cache_api, files) = storage.origin_storage.storage_bytes(scope);
            self.stats = Stats {
                cookies: http.cookies.count_scope(scope),
                local: storage.origin_storage.scope_bytes(scope),
                databases,
                cache_api,
                files,
                memory,
                disk,
            }
        }
    }
    pub fn set(&mut self, screen: Screen) {
        self.screen = screen;
        self.painted = false;
    }
    pub fn button(&self, layout: &ChromeLayout, x: f32, y: f32) -> bool {
        match self.screen {
            Screen::Confirm(_) => {
                layout.site_info_cancel.contains(x, y) || layout.site_info_confirm.contains(x, y)
            }
            Screen::Busy => false,
            _ => {
                layout.site_info_clear_btn.contains(x, y)
                    || (self.scope.is_some() && layout.site_info_cache.contains(x, y))
            }
        }
    }
}

pub(super) fn layout(cl: &mut ChromeLayout, width: f32) {
    let w = 366f32.min((width - 24.).max(1.));
    let x = cl.omnibox_rect.x.min(width - w - 12.).max(0.);
    let y = cl.omnibox_rect.y + cl.omnibox_rect.height + 6.;
    cl.site_info_rect = Rect {
        x,
        y,
        width: w,
        height: 264.,
    };
    let full = |offset| Rect {
        x: x + 16.,
        y: y + offset,
        width: (w - 32.).max(1.),
        height: 32.,
    };
    cl.site_info_clear_btn = full(176.);
    cl.site_info_cache = full(216.);
    // Distinct from both entry buttons so double clicking can never confirm.
    let half = ((w - 40.) * 0.5).max(1.);
    cl.site_info_cancel = Rect {
        width: half,
        ..full(129.)
    };
    cl.site_info_confirm = Rect {
        x: x + 24. + half,
        width: half,
        ..full(129.)
    };
}

fn size(n: usize) -> String {
    if n < 1024 {
        format!("{n} Б")
    } else if n < 1024 * 1024 {
        format!("{:.1} КиБ", n as f64 / 1024.).replace('.', ",")
    } else {
        format!("{:.1} МиБ", n as f64 / 1048576.).replace('.', ",")
    }
}
struct Surface<'a> {
    painter: &'a mut Painter,
    fonts: &'a mut FontSystem,
    pal: &'a UiPalette,
    rect: Rect,
    mouse: (f32, f32),
}
type Color = [u8; 4];
impl Surface<'_> {
    fn text(&mut self, y: f32, text: &str, size: f32, weight: u16, color: Color) {
        let r = self.rect;
        let family = if weight >= 700 { FONT_HEADING } else { FONT_UI };
        self.painter.draw_text(
            self.fonts,
            r.x + 17.,
            r.y + y,
            text,
            family,
            size,
            weight,
            false,
            0.,
            color,
        );
    }
    fn domain(&mut self, s: &str) {
        let text = super::address::suffix(s, self.fonts, 16., 700, self.rect.width - 37.);
        self.text(29., &text, 16., 700, self.pal.text);
    }
    fn line(&mut self, y: f32) {
        let r = self.rect;
        self.painter
            .fill_rect(r.x + 16., r.y + y, r.width - 32., 1., self.pal.border);
    }
    fn button(&mut self, r: Rect, label: &str, confirm: bool) {
        let p = self.pal;
        let hover = r.contains(self.mouse.0, self.mouse.1);
        let bg = match (confirm, hover) {
            (true, true) => [196, 14, 54, 255],
            (true, false) => p.primary,
            (false, true) => p.btn_hover,
            _ => p.omnibox_bg,
        };
        self.painter
            .fill_rounded_rect(r.x, r.y, r.width, r.height, [8.; 4], bg);
        let w = self
            .fonts
            .measure_text(label, FONT_UI, 13., 600, false, 0.);
        self.painter
            .push_clip(r.x + 6., r.y, r.width - 12., r.height);
        self.painter.draw_text(
            self.fonts,
            r.x + (r.width - w) * 0.5,
            r.y + 21.,
            label,
            FONT_UI,
            13.,
            600,
            false,
            0.,
            if confirm { p.on_primary } else { p.text },
        );
        self.painter.pop_clip();
    }
}
pub(super) fn paint(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    cl: &ChromeLayout,
    state: &ChromeRenderState<'_>,
    panel: &Panel,
    p: &UiPalette,
) {
    let r = cl.site_info_rect;
    let tab = &state.tabs[state.active_tab];
    if !panel.valid(tab) || r.width < 40. {
        return;
    }
    painter.draw_box_shadow(
        r.x,
        r.y,
        r.width,
        r.height,
        [14.; 4],
        0.,
        8.,
        24.,
        0.,
        [0, 0, 0, 110],
    );
    painter.fill_rounded_rect(r.x, r.y, r.width, r.height, [12.; 4], p.panel_bg);
    painter.stroke_rounded_border(
        r.x,
        r.y,
        r.width,
        r.height,
        [12.; 4],
        [1.; 4],
        [p.border; 4],
    );
    painter.push_clip(r.x + 8., r.y + 6., r.width - 16., r.height - 12.);
    let mut ui = Surface {
        painter,
        fonts,
        pal: p,
        rect: r,
        mouse: state.mouse_pos,
    };
    let global = panel.scope.as_ref().is_some_and(|s| s.domain().is_none());
    let Some(scope) = panel.scope.as_ref() else {
        ui.domain(if tab.url.scheme == "about" {
            "Ferrum"
        } else {
            "Локальная страница"
        });
        ui.text(57., "Данные сайта здесь недоступны", 13., 400, p.muted);
        ui.line(78.);
        ui.text(107., "Управлять сохранёнными данными", 13., 400, p.text);
        ui.text(128., "всех сайтов можно в настройках.", 13., 400, p.text);
        ui.button(cl.site_info_clear_btn, "Открыть настройки", false);
        ui.painter.pop_clip();
        return;
    };
    ui.domain(scope.domain().unwrap_or("Все сайты"));
    match panel.screen {
        Screen::Confirm(action) => {
            let data = action == Removal::CookiesAndStorage;
            ui.text(
                57.,
                match (data, global) {
                    (true, true) => "Удалить cookie и данные всех сайтов?",
                    (false, true) => "Очистить HTTP-кэш всех сайтов?",
                    (true, false) => "Удалить cookie и данные сайта?",
                    (false, false) => "Очистить HTTP-кэш сайта?",
                },
                14.,
                600,
                p.text,
            );
            ui.text(
                84.,
                if data {
                    "Удалятся cookie, файлы сайта, базы и Cache API."
                } else {
                    "Удалятся копии страниц, изображений"
                },
                13.,
                400,
                p.muted,
            );
            ui.text(
                104.,
                if data {
                    "Возможно, придётся войти заново."
                } else {
                    "и фрагментов видео в памяти и на диске."
                },
                13.,
                400,
                p.muted,
            );
            ui.button(cl.site_info_cancel, "Отмена", false);
            ui.button(cl.site_info_confirm, "Удалить", true);
            ui.line(183.);
            ui.text(
                210.,
                if global {
                    "Действие затронет все сайты профиля."
                } else {
                    "Будут затронуты и поддомены сайта."
                },
                12.5,
                400,
                p.muted,
            );
            ui.text(232., "История и загрузки сохранятся.", 12.5, 400, p.muted);
        }
        Screen::Busy => {
            ui.text(86., "Выполняется очистка данных…", 14., 600, p.muted);
            ui.text(
                113.,
                "Можно продолжать работу в браузере.",
                13.,
                400,
                p.text,
            );
        }
        _ => {
            let secure = tab.has_verified_connection();
            let (label, color) = if global {
                ("Данные этого профиля", p.muted)
            } else if secure {
                ("Соединение защищено", p.ok_green)
            } else if tab.loaded_from_cache {
                ("Копия страницы из кэша", p.muted)
            } else if tab.is_loading() {
                ("Устанавливается соединение", p.muted)
            } else {
                ("Нет защищённого соединения", [231, 136, 40, 255])
            };
            ui.text(54., label, 13., 600, color);
            let transport = if global {
                "Cookie, локальные хранилища и HTTP-кэш".into()
            } else {
                let mut fields = Vec::new();
                if let Some(v) = tab.http_version {
                    fields.push(v.name())
                }
                if let Some(t) = tab.tls_info.as_deref() {
                    fields.push(t)
                }
                if tab.content_policy() {
                    fields.push("CSP")
                }
                if fields.is_empty() {
                    fields.push(if tab.loaded_from_cache {
                        "Нет нового соединения"
                    } else {
                        "Нет данных о соединении"
                    })
                }
                fields.join(" · ")
            };
            ui.text(74., &transport, 12., 400, p.muted);
            ui.line(83.);
            let stats = &panel.stats;
            ui.text(
                101.,
                &format!(
                    "Cookie {}   localStorage {}   OPFS {}",
                    stats.cookies,
                    size(stats.local),
                    size(stats.files)
                ),
                13.,
                400,
                p.text,
            );
            ui.text(
                120.,
                &format!(
                    "IndexedDB {}     Cache API {}",
                    size(stats.databases),
                    size(stats.cache_api)
                ),
                13.,
                400,
                p.text,
            );
            ui.text(
                139.,
                &format!(
                    "HTTP-кэш в памяти {}    На диске {}",
                    size(stats.memory),
                    size(stats.disk)
                ),
                13.,
                400,
                p.text,
            );
            let (status, col) = match panel.screen {
                Screen::Failed => (
                    "Не удалось удалить все данные. Повторите попытку.",
                    [225, 100, 80, 255],
                ),
                Screen::Done(Removal::Cache) => ("HTTP-кэш очищен", p.ok_green),
                Screen::Done(_) => ("Cookie и данные сайтов удалены", p.ok_green),
                _ if global => ("Действия применяются ко всем сайтам.", p.muted),
                _ => ("Включая поддомены и встроенные сервисы", p.muted),
            };
            ui.text(160., status, 12., 400, col);
            ui.button(
                cl.site_info_clear_btn,
                if global {
                    "Удалить данные всех сайтов…"
                } else {
                    "Удалить cookie и данные сайта…"
                },
                false,
            );
            ui.button(
                cl.site_info_cache,
                if global {
                    "Очистить HTTP-кэш всех сайтов…"
                } else {
                    "Очистить HTTP-кэш сайта…"
                },
                false,
            );
        }
    }
    ui.painter.pop_clip();
}
