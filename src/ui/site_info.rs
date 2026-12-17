//! Native browser surface. The page cannot supply button labels, a site
//! name, a confirmation action or a target for data removal.
use super::*;
use crate::assets::{FONT_HEADING, FONT_UI};
use crate::i18n::format_bytes;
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

fn wrap_lines(
    fonts: &mut FontSystem,
    text: &str,
    family: &str,
    size: f32,
    weight: u16,
    max_width: f32,
    max_lines: usize,
) -> Vec<String> {
    if max_lines == 0 || text.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut remaining = text.trim();
    while !remaining.is_empty() && lines.len() < max_lines {
        if fonts.measure_text(remaining, family, size, weight, false, 0.) <= max_width {
            lines.push(remaining.to_owned());
            break;
        }
        if lines.len() + 1 == max_lines {
            let elided = super::address::elide(remaining, false, |s| {
                fonts.measure_text(s, family, size, weight, false, 0.) <= max_width
            });
            lines.push(elided);
            break;
        }
        let bounds: Vec<usize> = ferrum_render::text::grapheme_boundaries(remaining).collect();
        let mut last_fit = bounds.get(1).copied().unwrap_or(remaining.len());
        let mut last_space: Option<usize> = None;
        for &end in bounds.iter().skip(1) {
            let slice = remaining[..end].trim_end();
            if fonts.measure_text(slice, family, size, weight, false, 0.) <= max_width {
                last_fit = end;
                if remaining[..end].ends_with(char::is_whitespace) {
                    last_space = Some(end);
                }
            } else {
                break;
            }
        }
        let split_at = last_space
            .filter(|&pos| pos > 0)
            .unwrap_or(last_fit)
            .max(1);
        let head = remaining[..split_at].trim_end();
        lines.push(head.to_owned());
        remaining = remaining[split_at..].trim_start();
    }
    lines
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
        let max_w = (r.width - 34.).max(20.);
        let shown = if self.fonts.measure_text(text, family, size, weight, false, 0.) > max_w {
            super::address::elide(text, false, |s| {
                self.fonts.measure_text(s, family, size, weight, false, 0.) <= max_w
            })
        } else {
            text.to_owned()
        };
        self.painter.draw_text(
            self.fonts,
            r.x + 17.,
            r.y + y,
            &shown,
            family,
            size,
            weight,
            false,
            0.,
            color,
        );
    }
    #[allow(clippy::too_many_arguments)]
    fn wrapped(
        &mut self,
        y: f32,
        text: &str,
        size: f32,
        weight: u16,
        color: Color,
        line_step: f32,
        max_lines: usize,
    ) {
        let r = self.rect;
        let family = if weight >= 700 { FONT_HEADING } else { FONT_UI };
        let max_w = (r.width - 34.).max(20.);
        let lines = wrap_lines(self.fonts, text, family, size, weight, max_w, max_lines);
        for (i, line) in lines.iter().enumerate() {
            self.painter.draw_text(
                self.fonts,
                r.x + 17.,
                r.y + y + i as f32 * line_step,
                line,
                family,
                size,
                weight,
                false,
                0.,
                color,
            );
        }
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
        let max_w = (r.width - 14.).max(12.);
        let shown = if self.fonts.measure_text(label, FONT_UI, 13., 600, false, 0.) > max_w {
            super::address::elide(label, false, |s| {
                self.fonts.measure_text(s, FONT_UI, 13., 600, false, 0.) <= max_w
            })
        } else {
            label.to_owned()
        };
        let w = self
            .fonts
            .measure_text(&shown, FONT_UI, 13., 600, false, 0.);
        self.painter
            .push_clip(r.x + 6., r.y, r.width - 12., r.height);
        self.painter.draw_text(
            self.fonts,
            r.x + (r.width - w) * 0.5,
            r.y + 21.,
            &shown,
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
    let lang = state.storage.settings.language;
    let s = lang.strings();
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
            s.site_info_local_page
        });
        ui.text(57., s.site_info_unavailable, 13., 400, p.muted);
        ui.line(78.);
        ui.wrapped(107., s.site_info_manage_in_settings, 13., 400, p.text, 20., 3);
        ui.button(cl.site_info_clear_btn, s.site_info_open_settings, false);
        ui.painter.pop_clip();
        return;
    };
    ui.domain(scope.domain().unwrap_or(s.site_info_all_sites));
    match panel.screen {
        Screen::Confirm(action) => {
            let data = action == Removal::CookiesAndStorage;
            ui.text(
                57.,
                match (data, global) {
                    (true, true) => s.site_info_confirm_clear_all_data,
                    (false, true) => s.site_info_confirm_clear_all_cache,
                    (true, false) => s.site_info_confirm_clear_site_data,
                    (false, false) => s.site_info_confirm_clear_site_cache,
                },
                14.,
                600,
                p.text,
            );
            ui.wrapped(
                84.,
                if data {
                    s.site_info_confirm_data_desc
                } else {
                    s.site_info_confirm_cache_desc
                },
                13.,
                400,
                p.muted,
                19.,
                2,
            );
            ui.button(cl.site_info_cancel, s.site_info_cancel, false);
            ui.button(cl.site_info_confirm, s.site_info_delete, true);
            ui.line(183.);
            ui.text(
                210.,
                if global {
                    s.site_info_scope_all_note
                } else {
                    s.site_info_scope_site_note
                },
                12.5,
                400,
                p.muted,
            );
            ui.text(232., s.site_info_history_kept, 12.5, 400, p.muted);
        }
        Screen::Busy => {
            ui.text(86., s.site_info_clearing, 14., 600, p.muted);
            ui.wrapped(113., s.site_info_can_continue, 13., 400, p.text, 19., 2);
        }
        _ => {
            let secure = tab.has_verified_connection();
            let (label, color) = if global {
                (s.site_info_profile_data, p.muted)
            } else if secure {
                (s.site_info_conn_secure, p.ok_green)
            } else if tab.loaded_from_cache {
                (s.site_info_conn_cached, p.muted)
            } else if tab.is_loading() {
                (s.site_info_conn_connecting, p.muted)
            } else {
                (s.site_info_conn_insecure, [231, 136, 40, 255])
            };
            ui.text(54., label, 13., 600, color);
            let transport = if global {
                s.site_info_transport_all.to_owned()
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
                        s.site_info_no_new_conn
                    } else {
                        s.site_info_no_conn_info
                    })
                }
                fields.join(" · ")
            };
            ui.text(74., &transport, 12., 400, p.muted);
            ui.line(83.);
            let stats = &panel.stats;
            let storage_line = s.site_info_stats_storage_line(
                stats.cookies,
                &format_bytes(lang, stats.local as u64),
                &format_bytes(lang, stats.files as u64),
            );
            ui.text(101., &storage_line, 13., 400, p.text);
            let db_line = s.site_info_stats_db_line(
                &format_bytes(lang, stats.databases as u64),
                &format_bytes(lang, stats.cache_api as u64),
            );
            ui.text(120., &db_line, 13., 400, p.text);
            let cache_line = s.site_info_stats_http_cache_line(
                &format_bytes(lang, stats.memory as u64),
                &format_bytes(lang, stats.disk as u64),
            );
            ui.text(139., &cache_line, 13., 400, p.text);
            let (status, col) = match panel.screen {
                Screen::Failed => (s.site_info_clear_failed, [225, 100, 80, 255]),
                Screen::Done(Removal::Cache) => (s.site_info_cache_cleared, p.ok_green),
                Screen::Done(_) => (s.site_info_data_cleared, p.ok_green),
                _ if global => (s.site_info_applies_all, p.muted),
                _ => (s.site_info_includes_subdomains, p.muted),
            };
            ui.text(160., status, 12., 400, col);
            ui.button(
                cl.site_info_clear_btn,
                if global {
                    s.site_info_btn_clear_all_data
                } else {
                    s.site_info_btn_clear_site_data
                },
                false,
            );
            ui.button(
                cl.site_info_cache,
                if global {
                    s.site_info_btn_clear_all_cache
                } else {
                    s.site_info_btn_clear_site_cache
                },
                false,
            );
        }
    }
    ui.painter.pop_clip();
}
