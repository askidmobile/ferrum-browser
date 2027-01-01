//! DevTools `Application` panel (`APP-11` / `P0-05`): origin storage summary
//! (`localStorage`, `sessionStorage`, cookies, IndexedDB, Cache API, OPFS).

use super::*;
use crate::assets::{FONT_MONO, FONT_UI};
use crate::i18n::{Language, format_bytes};
use crate::tab::inspector::ApplicationSnapshot;

#[inline]
fn item_center_y(rect: Rect, font_size: f32) -> f32 {
    rect.y + rect.height * 0.5 + font_size * 0.36
}

#[derive(Debug, Clone, Default)]
pub struct AppViewState {
    pub scroll: usize,
}

#[derive(Debug, Clone, Default)]
pub struct DevToolsAppStore {
    per_tab: std::collections::HashMap<u32, AppViewState>,
}

impl DevToolsAppStore {
    pub fn get(&self, tab_id: u32) -> Option<&AppViewState> {
        self.per_tab.get(&tab_id)
    }

    pub fn get_or_default_mut(&mut self, tab_id: u32) -> &mut AppViewState {
        self.per_tab.entry(tab_id).or_default()
    }

    pub fn remove_tab(&mut self, tab_id: u32) {
        self.per_tab.remove(&tab_id);
    }
}

#[derive(Debug, Clone, Default)]
pub struct AppHitRects {
    pub max_scroll: usize,
}

#[allow(clippy::too_many_arguments)]
pub fn paint(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    body: Rect,
    snapshot: Option<&ApplicationSnapshot>,
    site_usage: (usize, usize, usize),
    view: Option<&AppViewState>,
    hits: &mut AppHitRects,
    pal: &UiPalette,
    lang: Language,
) {
    *hits = AppHitRects::default();
    let is_ru = lang == Language::Ru;
    let Some(snap) = snapshot else {
        let msg = if is_ru {
            "Данные хранилища для этой страницы недоступны."
        } else {
            "No storage data available for this page."
        };
        painter.draw_text(
            fonts,
            body.x + 4.0,
            body.y + 18.0,
            msg,
            FONT_UI,
            11.0,
            400,
            false,
            0.0,
            pal.muted,
        );
        return;
    };

    let mut rows: Vec<(bool, String, String)> = Vec::new();
    let origin_lbl = if is_ru { "Источник" } else { "Origin" };
    rows.push((true, origin_lbl.to_owned(), snap.origin.clone()));
    rows.push((
        true,
        String::from("Cookies"),
        format!("{} · {}", snap.cookie_count, if snap.cookie_preview.is_empty() { "—" } else { &snap.cookie_preview }),
    ));
    rows.push((
        false,
        String::from("localStorage"),
        format!("{} ({})", format_bytes(lang, snap.local_bytes as u64), snap.local_storage.len()),
    ));
    rows.push((
        false,
        String::from("sessionStorage"),
        format!("{} ({})", format_bytes(lang, snap.session_bytes as u64), snap.session_storage.len()),
    ));
    let idb_b = site_usage.0.max(snap.indexed_db_bytes);
    let cache_b = site_usage.1.max(snap.cache_api_bytes);
    let opfs_b = site_usage.2.max(snap.opfs_bytes);
    rows.push((
        false,
        String::from("IndexedDB"),
        format_bytes(lang, idb_b as u64),
    ));
    rows.push((
        false,
        String::from("Cache API"),
        format_bytes(lang, cache_b as u64),
    ));
    rows.push((
        false,
        String::from("OPFS"),
        format_bytes(lang, opfs_b as u64),
    ));

    rows.push((true, String::from("— localStorage —"), String::new()));
    if snap.local_storage.is_empty() {
        rows.push((false, if is_ru { "(пусто)" } else { "(empty)" }.to_owned(), String::new()));
    } else {
        for (k, v) in &snap.local_storage {
            rows.push((false, k.clone(), v.clone()));
        }
    }

    rows.push((true, String::from("— sessionStorage —"), String::new()));
    if snap.session_storage.is_empty() {
        rows.push((false, if is_ru { "(пусто)" } else { "(empty)" }.to_owned(), String::new()));
    } else {
        for (k, v) in &snap.session_storage {
            rows.push((false, k.clone(), v.clone()));
        }
    }

    let row_h = 18.0;
    let visible = ((body.height - 8.0) / row_h).floor().max(1.0) as usize;
    hits.max_scroll = rows.len().saturating_sub(visible);
    let start = view.map_or(0, |v| v.scroll).min(hits.max_scroll);

    let mut y = body.y + 4.0;
    let key_w = (body.width * 0.42).clamp(80.0, 170.0);
    for (is_hdr, k, v) in rows.iter().skip(start).take(visible) {
        let r = Rect {
            x: body.x,
            y,
            width: body.width,
            height: row_h,
        };
        if *is_hdr {
            painter.fill_rect(r.x, r.y + row_h - 1.0, r.width, 1.0, pal.border);
        }
        let kf = address::elide(k, false, |t| {
            fonts.measure_text(t, FONT_MONO, 10.5, if *is_hdr { 700 } else { 400 }, false, 0.0)
                <= key_w - 6.0
        });
        painter.draw_text(
            fonts,
            r.x + 4.0,
            item_center_y(r, 10.5),
            &kf,
            FONT_MONO,
            10.5,
            if *is_hdr { 700 } else { 400 },
            false,
            0.0,
            if *is_hdr { pal.link } else { pal.text },
        );
        if !v.is_empty() {
            let vf = address::elide(v, false, |t| {
                fonts.measure_text(t, FONT_MONO, 10.5, 400, false, 0.0)
                    <= (body.width - key_w - 8.0).max(24.0)
            });
            painter.draw_text(
                fonts,
                r.x + key_w,
                item_center_y(r, 10.5),
                &vf,
                FONT_MONO,
                10.5,
                400,
                false,
                0.0,
                pal.muted,
            );
        }
        y += row_h;
    }
}
