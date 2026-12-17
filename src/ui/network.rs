//! Compact, newest-first network inspector. The list and the hovered request
//! share column widths and never expose a query string as a resource name.
use super::*;
use crate::assets::FONT_MONO;
use crate::i18n::{Language, format_bytes, format_duration_ms};
use crate::tab::NetLogEntry;

fn columns(entry: &NetLogEntry, lang: Language) -> (String, String, String) {
    let s = lang.strings();
    let status = if entry.status == 0 {
        if entry.content_type.is_empty() {
            "—"
        } else {
            s.net_err_badge
        }
        .to_owned()
    } else if entry.from_cache && entry.transfer_size > 0 {
        "304".to_owned()
    } else {
        entry.status.to_string()
    };
    let size = if entry.from_cache && entry.transfer_size == 0 {
        s.net_cache_badge.to_owned()
    } else if entry.from_cache || entry.status == 0 {
        "—".to_owned()
    } else {
        format_bytes(lang, entry.encoded_body_size as u64)
    };
    let duration = format_duration_ms(lang, entry.duration_ms);
    (status, size, duration)
}

pub(super) fn paint(
    p: &mut Painter,
    fonts: &mut FontSystem,
    area: Rect,
    entries: &[NetLogEntry],
    mouse: (f32, f32),
    pal: &UiPalette,
    lang: Language,
) {
    let s = lang.strings();
    let left = area.x + 5.;
    let right = area.right() - 5.;
    let size_end = right - 61.;
    let name_x = left + 36.;
    let name_width = (size_end - 75. - name_x).max(12.);
    let label = |p: &mut Painter, fonts: &mut FontSystem, x, y, value: &str, color, end: bool| {
        let dx = if end {
            fonts.measure_text(value, FONT_MONO, 11., 400, false, 0.)
        } else {
            0.
        };
        p.draw_text(
            fonts,
            x - dx,
            y,
            value,
            FONT_MONO,
            11.,
            400,
            false,
            0.,
            color,
        );
    };
    for (x, heading, end) in [
        (left, s.net_col_status, false),
        (name_x, s.net_col_resource, false),
        (size_end, s.net_col_size, true),
        (right, s.net_col_time, true),
    ] {
        label(p, fonts, x, area.y + 16., heading, pal.muted, end);
    }
    p.fill_rect(area.x, area.y + 24., area.width, 1., pal.border);
    if entries.is_empty() {
        label(
            p,
            fonts,
            left,
            area.y + 48.,
            s.net_empty,
            pal.muted,
            false,
        );
        return;
    }
    let details = area.height >= 178.;
    let bottom = area.bottom() - if details { 76. } else { 0. };
    let row_h = ((bottom - area.y - 26.) / 28.).clamp(18., 25.);
    let mut y = area.y + 26.;
    let mut selected = None;
    for entry in entries.iter().rev().take(28) {
        if y + row_h > bottom + 0.5 {
            break;
        }
        if area.contains(mouse.0, mouse.1) && (y..y + row_h).contains(&mouse.1) {
            p.fill_rounded_rect(area.x, y, area.width, row_h, [4.; 4], pal.btn_hover);
            selected = Some(entry);
        }
        let color = match entry.status {
            0 if entry.content_type.is_empty() => pal.muted,
            0 | 400.. => pal.danger,
            _ if entry.from_cache => pal.link,
            _ => pal.ok_green,
        };
        let (code, size, time) = columns(entry, lang);
        let raw = entry.url.split(['?', '#']).next().unwrap_or_default();
        let name = raw
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default();
        let name = crate::storage::links::text(name, 180);
        let name = address::elide(&name, false, |text| {
            fonts.measure_text(text, FONT_MONO, 11., 400, false, 0.) <= name_width
        });
        let line = y + row_h * 0.5 + 4.;
        label(p, fonts, left, line, &code, color, false);
        label(p, fonts, name_x, line, &name, pal.text, false);
        label(
            p,
            fonts,
            size_end,
            line,
            &size,
            if entry.from_cache { color } else { pal.text },
            true,
        );
        label(p, fonts, right, line, &time, pal.muted, true);
        y += row_h;
    }
    if details && let Some(entry) = selected.or_else(|| entries.last()) {
        p.fill_rect(area.x, bottom + 2., area.width, 1., pal.border);
        let name = crate::storage::links::display_address(&entry.url, lang);
        let opaque = entry.status == 0 && entry.content_type.is_empty();
        let origin = match (entry.from_cache, entry.transfer_size) {
            _ if opaque => s.net_opaque_response,
            (true, 0) => s.net_local_copy,
            (true, _) => s.net_revalidated,
            _ => entry.content_type.split(';').next().unwrap_or_default(),
        };
        let info = [
            format!("{} {}", entry.method, name),
            crate::storage::links::text(origin, 120),
            if opaque {
                s.net_opaque_hidden.to_owned()
            } else if entry.status == 0 {
                s.net_incomplete.to_owned()
            } else {
                s.net_after_decoding_label(&format_bytes(lang, entry.size_bytes as u64))
            },
        ];
        for (i, text) in info.iter().enumerate() {
            let value = address::elide(text, false, |v| {
                fonts.measure_text(v, FONT_MONO, 11., 400, false, 0.) <= right - left
            });
            label(
                p,
                fonts,
                left,
                bottom + 21. + i as f32 * 20.,
                &value,
                if i == 0 { pal.text } else { pal.muted },
                false,
            );
        }
    }
}
