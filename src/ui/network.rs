//! Compact, newest-first network inspector. The list and the hovered request
//! share column widths and never expose a query string as a resource name.
use super::*;
use crate::assets::FONT_MONO;
use crate::tab::NetLogEntry;

fn bytes(n: usize) -> String {
    if n < 1024 {
        format!("{n} Б")
    } else if n < 1024 * 1024 {
        format!("{:.1} КиБ", n as f64 / 1024.).replace('.', ",")
    } else {
        format!("{:.1} МиБ", n as f64 / 1048576.).replace('.', ",")
    }
}

fn columns(entry: &NetLogEntry) -> (String, String, String) {
    let status = if entry.status == 0 {
        if entry.content_type.is_empty() {
            "—"
        } else {
            "ERR"
        }
        .to_owned()
    } else if entry.from_cache && entry.transfer_size > 0 {
        "304".to_owned()
    } else {
        entry.status.to_string()
    };
    let size = if entry.from_cache && entry.transfer_size == 0 {
        "Кэш".to_owned()
    } else if entry.from_cache || entry.status == 0 {
        "—".to_owned()
    } else {
        bytes(entry.encoded_body_size)
    };
    let duration = if entry.duration_ms >= 1000 {
        format!("{:.2} с", entry.duration_ms as f64 / 1000.).replace('.', ",")
    } else {
        format!("{} мс", entry.duration_ms)
    };
    (status, size, duration)
}

pub(super) fn paint(
    p: &mut Painter,
    fonts: &mut FontSystem,
    area: Rect,
    entries: &[NetLogEntry],
    mouse: (f32, f32),
    pal: &UiPalette,
) {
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
        (left, "Код", false),
        (name_x, "Ресурс", false),
        (size_end, "Тело", true),
        (right, "Время", true),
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
            "Пока нет запросов",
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
        let (code, size, time) = columns(entry);
        let raw = entry.url.split(['?', '#']).next().unwrap_or_default();
        let name = raw
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default();
        let name = crate::storage::links::text(name, 180);
        let name = address::elide(&name, false, |s| {
            fonts.measure_text(s, FONT_MONO, 11., 400, false, 0.) <= name_width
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
        let name = crate::storage::links::display_address(&entry.url);
        let opaque = entry.status == 0 && entry.content_type.is_empty();
        let origin = match (entry.from_cache, entry.transfer_size) {
            _ if opaque => "Непрозрачный ответ",
            (true, 0) => "Локальная копия",
            (true, _) => "Копия подтверждена сервером",
            _ => entry.content_type.split(';').next().unwrap_or_default(),
        };
        let info = [
            format!("{} {}", entry.method, name),
            crate::storage::links::text(origin, 120),
            if opaque {
                "Статус и размер ответа скрыты".to_owned()
            } else if entry.status == 0 {
                "Запрос не завершён".to_owned()
            } else {
                format!("После декодирования · {}", bytes(entry.size_bytes))
            },
        ];
        for (i, text) in info.iter().enumerate() {
            let value = address::elide(text, false, |s| {
                fonts.measure_text(s, FONT_MONO, 11., 400, false, 0.) <= right - left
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
