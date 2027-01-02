//! Отрисовка фирменного UI-хрома Ferrum Browser по гайду «Железо и рубин»:
//! вкладки 38 px со скошенным краем активной вкладки и линией 2 px, панель
//! навигации 44 px, кнопки 32×32 с иконками из набора, адресная строка 32 px
//! radius 8 px с фокусом 2 px, закладки 30 px, состояния наведения 120 мс и
//! подсказки 160 мс.

use super::motion;
use super::*;
use crate::assets::{FONT_MONO, FONT_UI, icon_path, mark_image};

const TAB_TITLE_SIZE: f32 = 13.0;
const SUGGESTION_ICON_SIZE: f32 = 18.0;

fn with_alpha(c: [u8; 4], a: f32) -> [u8; 4] {
    let k = a.clamp(0.0, 1.0) * (c[3] as f32 / 255.0);
    [c[0], c[1], c[2], (k * 255.0).round() as u8]
}

fn item_center_y(rect: Rect, font_size: f32) -> f32 {
    rect.y + rect.height * 0.5 + font_size * 0.36
}

/// Активная вкладка: трапеция с более широким низом, скошенным левым краем
/// и скруглёнными верхними углами. Нижняя кромка сливается с панелью навигации.
fn fill_active_tab(painter: &mut Painter, tr: Rect, color: [u8; 4]) {
    let h = tr.height.max(1.0);
    let rows = h.ceil() as usize;
    let rr = TAB_RADIUS.min(h * 0.5);
    let right_skew = 8.0f32;
    for row in 0..rows {
        let y = tr.y + row as f32;
        if y >= tr.bottom() {
            break;
        }
        let rel = (y - tr.y).clamp(0.0, h);
        let t = rel / h;
        let mut left = tr.x + TAB_SKEW * (1.0 - t);
        let mut right = tr.right() - right_skew * (1.0 - t);
        if rel < rr {
            let dy = rr - rel;
            let dx = rr - (rr * rr - dy * dy).max(0.0).sqrt();
            left += dx;
            right -= dx;
        }
        if right > left + 0.5 {
            painter.fill_rect(left, y, right - left, 1.0, color);
        }
    }
}

/// Рисует фон наведения с учётом 120-мс перехода.
#[allow(clippy::too_many_arguments)]
fn hover_bg(
    painter: &mut Painter,
    r: Rect,
    id: u64,
    hovered: bool,
    radii: [f32; 4],
    pal: &UiPalette,
) {
    let p = motion::hover_progress(id, hovered);
    if p > 0.01 {
        painter.fill_rounded_rect(
            r.x,
            r.y,
            r.width,
            r.height,
            radii,
            with_alpha(pal.btn_hover, p),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_icon_btn_sized(
    painter: &mut Painter,
    r: Rect,
    svg_d: &str,
    enabled: bool,
    toggled: bool,
    mx: f32,
    my: f32,
    pal: &UiPalette,
    id: u64,
    icon_size: f32,
    thickness: f32,
) {
    if r.width <= 0.0 || r.height <= 0.0 {
        return;
    }
    let hovered = enabled && r.contains(mx, my);
    let p = motion::hover_progress(id, hovered);
    if toggled {
        painter.fill_rounded_rect(r.x, r.y, r.width, r.height, [8.0; 4], pal.selection_bg);
    } else if p > 0.01 {
        painter.fill_rounded_rect(
            r.x,
            r.y,
            r.width,
            r.height,
            [8.0; 4],
            with_alpha(pal.btn_hover, p),
        );
    }
    let mut col = if toggled {
        pal.link
    } else if enabled {
        pal.text
    } else {
        pal.muted
    };
    if !enabled {
        col[3] = 120;
    }
    let ix = r.x + (r.width - icon_size) * 0.5;
    let iy = r.y + (r.height - icon_size) * 0.5;
    painter.stroke_svg_icon(svg_d, ix, iy, icon_size, 24.0, thickness, col);
}

#[allow(clippy::too_many_arguments)]
fn draw_icon_btn(
    painter: &mut Painter,
    r: Rect,
    svg_d: &str,
    enabled: bool,
    toggled: bool,
    mx: f32,
    my: f32,
    pal: &UiPalette,
    id: u64,
) {
    draw_icon_btn_sized(
        painter,
        r,
        svg_d,
        enabled,
        toggled,
        mx,
        my,
        pal,
        id,
        NAV_ICON_SIZE,
        1.8,
    );
}

fn stroke_icon(
    painter: &mut Painter,
    name: &str,
    x: f32,
    y: f32,
    size: f32,
    thickness: f32,
    color: [u8; 4],
) {
    painter.stroke_svg_icon(icon_path(name), x, y, size, 24.0, thickness, color);
}

fn paint_tab_icon(
    painter: &mut Painter,
    tab: &Tab,
    is_active: bool,
    x: f32,
    y: f32,
    size: f32,
    dark: bool,
    pal: &UiPalette,
    anim_phase: f32,
) {
    if tab.is_loading() {
        let pulse = ((anim_phase * 5.0).sin() * 0.35 + 0.65).clamp(0.2, 1.0);
        let c = with_alpha(pal.accent, pulse);
        let d = size * 0.68;
        painter.fill_rounded_rect(
            x + (size - d) * 0.5,
            y + (size - d) * 0.5,
            d,
            d,
            [d * 0.5; 4],
            c,
        );
        return;
    }
    if let Some(fav) = &tab.favicon {
        painter.draw_image(x, y, size, size, [3.0; 4], fav, 1.0);
        return;
    }
    let col = if is_active { pal.text } else { pal.muted };
    if tab.url.scheme == "about" {
        match tab.url.opaque.as_deref().unwrap_or("").to_ascii_lowercase().as_str() {
            "downloads" => {
                stroke_icon(painter, "downloads", x, y, size, 1.7, col);
                return;
            }
            "bookmarks" => {
                stroke_icon(painter, "bookmark", x, y, size, 1.7, col);
                return;
            }
            "history" => {
                stroke_icon(painter, "history", x, y, size, 1.7, col);
                return;
            }
            "settings" => {
                stroke_icon(painter, "settings", x, y, size, 1.7, col);
                return;
            }
            "cache" => {
                stroke_icon(painter, "archive", x, y, size, 1.7, col);
                return;
            }
            _ => {
                let img = mark_image(dark);
                painter.draw_image(x, y, size, size, [0.0; 4], img, 1.0);
                return;
            }
        }
    }
    stroke_icon(painter, "globe", x, y, size, 1.7, col);
}

/// Рисует окно подсказки рядом с элементом управления.
fn paint_tooltip(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    label: &str,
    anchor: Rect,
    pal: &UiPalette,
) {
    let tw = fonts.measure_text(label, FONT_UI, 12.0, 500, false, 0.0);
    let w = tw + 16.0;
    let h = 24.0;
    let mut x = anchor.x + (anchor.width - w) * 0.5;
    let max_x = painter.width as f32 - w - 6.0;
    x = x.clamp(6.0, max_x.max(6.0));
    let mut y = anchor.bottom() + 6.0;
    if y + h > painter.height as f32 - 6.0 {
        y = (anchor.y - h - 6.0).max(6.0);
    }
    painter.draw_box_shadow(x, y, w, h, [6.0; 4], 0.0, 4.0, 10.0, 0.0, [0, 0, 0, 70]);
    painter.fill_rounded_rect(x, y, w, h, [6.0; 4], pal.tooltip_bg);
    painter.draw_text(
        fonts,
        x + 8.0,
        y + 16.0,
        label,
        FONT_UI,
        12.0,
        500,
        false,
        0.0,
        pal.tooltip_text,
    );
}

fn hovered_control(
    layout: &ChromeLayout,
    state: &ChromeRenderState<'_>,
    active: &Tab,
) -> Option<(u64, &'static str, Rect)> {
    if state.context_menu.is_some() || state.show_site_info {
        return None;
    }
    let s = state.storage.settings.language.strings();
    let (mx, my) = state.mouse_pos;
    let check = |id: u64, label: &'static str, r: Rect| -> Option<(u64, &'static str, Rect)> {
        (r.width > 0.0 && r.height > 0.0 && r.contains(mx, my)).then_some((id, label, r))
    };
    for (id, label, r) in [
        (901u64, s.tooltip_minimize, layout.win_min_btn),
        (
            902,
            if state.is_maximized {
                s.tooltip_restore
            } else {
                s.tooltip_maximize
            },
            layout.win_max_btn,
        ),
        (903, s.tooltip_close, layout.win_close_btn),
        (904, s.new_tab, layout.new_tab_btn),
        (
            905,
            if active.is_loading() {
                s.tooltip_stop
            } else {
                s.reload
            },
            layout.reload_btn,
        ),
        (906, s.nav_back, layout.back_btn),
        (907, s.nav_forward, layout.fwd_btn),
        (908, s.nav_home, layout.home_btn),
        (909, s.tooltip_site_info, layout.lock_btn),
        (910, s.tooltip_bookmark, layout.star_btn),
        (911, s.tooltip_zoom_out, layout.zoom_out_btn),
        (912, s.tooltip_zoom_reset, layout.zoom_reset_btn),
        (913, s.tooltip_zoom_in, layout.zoom_in_btn),
        (914, s.find_in_page, layout.find_btn),
        (915, s.tooltip_toggle_theme, layout.theme_btn),
        (916, s.devtools, layout.devtools_btn),
        (917, s.tooltip_menu, layout.menu_btn),
    ] {
        if let Some(hit) = check(id, label, r) {
            return Some(hit);
        }
    }
    if state.show_find {
        for (id, label, r) in [
            (920u64, s.tooltip_find_prev, layout.find_prev_btn),
            (921, s.tooltip_find_next, layout.find_next_btn),
            (922, s.tooltip_find_close, layout.find_close_btn),
        ] {
            if let Some(hit) = check(id, label, r) {
                return Some(hit);
            }
        }
    }
    if state.show_devtools && state.devtools_tab == DevToolsTab::Console {
        for (id, label, r) in [
            (925u64, s.devtools_console_copy, layout.devtools_console_copy_btn),
            (926, s.devtools_console_copy_all, layout.devtools_console_copy_all_btn),
            (927, s.devtools_console_clear, layout.devtools_console_clear_btn),
        ] {
            if let Some(hit) = check(id, label, r) {
                return Some(hit);
            }
        }
    }
    for &(idx, _, cr) in &layout.tab_rects {
        if cr.contains(mx, my) {
            return Some((930 + idx as u64, s.tooltip_close_tab, cr));
        }
    }
    None
}

pub fn is_hovering_top_tooltip_control(layout: &ChromeLayout, mouse_pos: (f32, f32)) -> bool {
    let (mx, my) = mouse_pos;
    let hits = |r: Rect| r.width > 0.0 && r.height > 0.0 && r.contains(mx, my);
    [
        layout.win_min_btn,
        layout.win_max_btn,
        layout.win_close_btn,
        layout.new_tab_btn,
        layout.reload_btn,
        layout.back_btn,
        layout.fwd_btn,
        layout.home_btn,
        layout.lock_btn,
        layout.star_btn,
        layout.zoom_out_btn,
        layout.zoom_reset_btn,
        layout.zoom_in_btn,
        layout.find_btn,
        layout.theme_btn,
        layout.devtools_btn,
        layout.menu_btn,
    ]
    .into_iter()
    .any(hits)
        || layout.tab_rects.iter().any(|&(_, _, cr)| cr.contains(mx, my))
}

/// Repaints ONLY the vertical scrollbar track & thumb, allowing scroll frames
/// with clean top chrome to skip redrawing the tab bar, toolbar, omnibox, and bookmarks.
pub fn paint_scrollbar(
    painter: &mut Painter,
    layout: &mut ChromeLayout,
    active: &Tab,
    mouse_pos: (f32, f32),
    dark: bool,
) {
    let pal = UiPalette::for_theme(dark);
    let (mx, my) = mouse_pos;
    let sb_track = layout.scrollbar_track;
    if sb_track.width > 0.0 && sb_track.x >= layout.webpage_viewport.right() {
        painter.fill_rect(sb_track.x, sb_track.y, sb_track.width, sb_track.height, pal.page_bg);
    }
    if sb_track.width > 0.0 && let Some(content_height) = active.page_height() {
        let total_h = (content_height * active.zoom).max(sb_track.height);
        if total_h > sb_track.height + 1.0 {
            let ratio = sb_track.height / total_h;
            let thumb_h = (sb_track.height * ratio).clamp(28.0, sb_track.height);
            let max_scroll = (total_h - sb_track.height).max(1.0);
            let scroll_frac = (active.scroll_y / max_scroll).clamp(0.0, 1.0);
            let thumb_y = sb_track.y + scroll_frac * (sb_track.height - thumb_h);
            let thumb_rect = Rect {
                x: sb_track.x + 2.0,
                y: thumb_y,
                width: sb_track.width - 4.0,
                height: thumb_h,
            };
            layout.scrollbar_thumb = thumb_rect;
            let hov = thumb_rect.contains(mx, my);
            painter.fill_rounded_rect(
                thumb_rect.x + 1.0,
                thumb_rect.y,
                (thumb_rect.width - 2.0).max(4.0),
                thumb_rect.height,
                [3.0; 4],
                if hov { pal.muted } else { pal.border },
            );
        }
    }
}

/// Repaints ONLY the bottom-left hovered-link status pill over the webpage viewport
/// without forcing a full top-chrome redraw or full-window texture upload.
pub fn paint_hovered_link_pill(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    layout: &ChromeLayout,
    active: &Tab,
    dark: bool,
    lang: crate::i18n::Language,
) {
    let Some(raw) = &active.hovered_link else {
        return;
    };
    let pal = UiPalette::for_theme(dark);
    let win_h = painter.height as f32;
    let preview = address::preview(raw, fonts, (layout.webpage_viewport.width - 32.0).max(1.0), lang);
    let link = preview.as_str();
    let tw = fonts
        .measure_text(link, FONT_UI, 12.0, 400, false, 0.0)
        .min(layout.webpage_viewport.width - 32.0);
    let pw = tw + 20.0;
    let py = win_h - 28.0;
    painter.fill_rounded_rect(6.0, py, pw, 22.0, [6.0; 4], pal.panel_bg);
    painter.stroke_rounded_border(
        6.0,
        py,
        pw,
        22.0,
        [6.0; 4],
        [1.0; 4],
        [pal.border; 4],
    );
    painter.push_clip(12.0, py, pw - 12.0, 22.0);
    painter.draw_text(
        fonts,
        14.0,
        py + 15.0,
        link,
        FONT_UI,
        12.0,
        400,
        false,
        0.0,
        pal.muted,
    );
    painter.pop_clip();
}

pub fn paint_browser_chrome(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    layout: &mut ChromeLayout,
    state: ChromeRenderState<'_>,
) {
    motion::set_reduced_motion(state.storage.settings.effective_reduced_motion());
    let lang = state.storage.settings.language;
    let s = lang.strings();
    let dark = state.storage.settings.dark_mode;
    let pal = UiPalette::for_theme(dark);
    let (mx, my) = state.mouse_pos;
    let active = &state.tabs[state.active_tab];
    let win_w = painter.width as f32;

    // 1. Ряд вкладок (38 px)
    let strip_bg = if state.storage.incognito {
        if dark {
            [42, 24, 62, 255]
        } else {
            [233, 224, 248, 255]
        }
    } else {
        pal.tab_strip_bg
    };
    painter.fill_rect(0.0, 0.0, win_w, TAB_BAR_H, strip_bg);

    if layout.vertical_tabs {
        let sb = layout.vertical_sidebar_rect;
        painter.fill_rect(sb.x, sb.y, sb.width, sb.height, strip_bg);
        painter.fill_rect(sb.right() - 1.0, sb.y, 1.0, sb.height, pal.border);
    }

    for &(gid, pill) in &layout.tab_group_pills {
        if let Some(group) = state.tab_groups.iter().find(|g| g.id == gid) {
            let gcol = group.color.rgba(dark);
            painter.fill_rounded_rect(pill.x, pill.y, pill.width, pill.height, [6.0; 4], gcol);
            let label = crate::storage::links::text(&group.title, 20);
            painter.push_clip(pill.x + 6.0, pill.y, (pill.width - 12.0).max(4.0), pill.height);
            painter.draw_text(
                fonts,
                pill.x + 8.0,
                item_center_y(pill, 11.5),
                &label,
                FONT_UI,
                11.5,
                600,
                false,
                0.0,
                if dark { [16, 17, 20, 255] } else { [255, 255, 255, 255] },
            );
            painter.pop_clip();
        }
    }

    for &(idx, tr, cr) in &layout.tab_rects {
        let tab = &state.tabs[idx];
        let is_active = idx == state.active_tab;
        let hovered = !is_active && tr.contains(mx, my);
        let hp = motion::hover_progress(1000 + idx as u64, hovered);
        let group_color = tab
            .group_id
            .and_then(|gid| state.tab_groups.iter().find(|g| g.id == gid))
            .map(|g| g.color.rgba(dark));
        if is_active {
            fill_active_tab(painter, tr, pal.toolbar_bg);
            let line_x = tr.x + TAB_SKEW + 2.0;
            let line_w = TAB_ACTIVE_LINE_W.min(tr.width - TAB_SKEW - 12.0).max(4.0);
            painter.fill_rounded_rect(
                line_x,
                tr.y,
                line_w,
                TAB_ACTIVE_LINE_H,
                [1.0; 4],
                group_color.unwrap_or(pal.active_line),
            );
        } else if hp > 0.01 {
            painter.fill_rounded_rect(
                tr.x,
                tr.y,
                tr.width,
                tr.height,
                [TAB_RADIUS; 4],
                with_alpha(pal.tab_hover_bg, hp),
            );
            if let Some(gc) = group_color {
                painter.fill_rect(tr.x + 4.0, tr.y, (tr.width - 8.0).max(4.0), 2.0, gc);
            }
        } else if let Some(gc) = group_color {
            painter.fill_rect(tr.x + 4.0, tr.y, (tr.width - 8.0).max(4.0), 2.0, gc);
        }

        let icon_s = 16.0;
        let icon_x = if tab.pinned {
            tr.x + (tr.width - icon_s) * 0.5
        } else {
            tr.x + if is_active { 12.0 } else { 10.0 }
        };
        let icon_y = tr.y + (tr.height - icon_s) * 0.5;
        paint_tab_icon(
            painter,
            tab,
            is_active,
            icon_x,
            icon_y,
            icon_s,
            dark,
            &pal,
            state.anim_phase,
        );

        if tab.pinned {
            if tab.muted {
                painter.fill_rounded_rect(tr.right() - 10.0, tr.y + 4.0, 6.0, 6.0, [3.0; 4], pal.warning);
            }
            continue;
        }

        let mute_reserve = if tab.muted { 16.0 } else { 0.0 };
        let text_x = icon_x + icon_s + 7.0;
        let text_w = (cr.x - text_x - 4.0 - mute_reserve).max(8.0);
        painter.push_clip(text_x, tr.y, text_w, tr.height);
        let title = crate::storage::links::text(&tab.title, 240);
        let weight = if is_active { 600 } else { 400 };
        let title = address::elide(&title, false, |label| {
            fonts.measure_text(label, FONT_UI, TAB_TITLE_SIZE, weight, false, 0.) <= text_w
        });
        painter.draw_text(
            fonts,
            text_x,
            item_center_y(tr, TAB_TITLE_SIZE),
            &title,
            FONT_UI,
            TAB_TITLE_SIZE,
            weight,
            false,
            0.0,
            if is_active { pal.text } else { pal.muted },
        );
        painter.pop_clip();

        if tab.muted {
            painter.stroke_svg_icon(
                "M11 5L6 9H2v6h4l5 4V5zM23 9l-6 6M17 9l6 6",
                cr.x - 16.0,
                cr.y + 3.0,
                12.0,
                24.0,
                1.7,
                pal.muted,
            );
        }

        // Кнопка закрытия вкладки
        let close_hover = cr.contains(mx, my);
        if close_hover {
            let p = motion::hover_progress(2000 + idx as u64, true);
            if p > 0.01 {
                painter.fill_rounded_rect(
                    cr.x,
                    cr.y,
                    cr.width,
                    cr.height,
                    [5.0; 4],
                    with_alpha(pal.btn_hover, p),
                );
            }
        } else {
            let _ = motion::hover_progress(2000 + idx as u64, false);
        }
        stroke_icon(
            painter,
            "close",
            cr.x + 4.0,
            cr.y + 4.0,
            12.0,
            1.6,
            if close_hover { pal.text } else { pal.muted },
        );
    }

    if layout.incognito_badge.width > 0.0 {
        let ib = layout.incognito_badge;
        painter.fill_rounded_rect(ib.x, ib.y, ib.width, ib.height, [11.0; 4], [124, 58, 237, 255]);
        painter.draw_text(
            fonts,
            ib.x + 9.0,
            item_center_y(ib, 11.5),
            "Incognito",
            FONT_UI,
            11.5,
            600,
            false,
            0.0,
            [255, 255, 255, 255],
        );
    }

    if layout.profile_btn.width > 0.0 {
        let pb = layout.profile_btn;
        hover_bg(painter, pb, 505, pb.contains(mx, my), [13.0; 4], &pal);
        let badge_col = if state.storage.incognito {
            [124, 58, 237, 255]
        } else {
            pal.accent
        };
        painter.fill_rounded_rect(pb.x + 3.0, pb.y + 3.0, 20.0, 20.0, [10.0; 4], badge_col);
        let initial = state
            .storage
            .profile_id
            .as_str()
            .chars()
            .next()
            .map(|c| c.to_ascii_uppercase().to_string())
            .unwrap_or_else(|| String::from("P"));
        painter.draw_text(
            fonts,
            pb.x + 9.0,
            item_center_y(pb, 11.5),
            &initial,
            FONT_UI,
            11.5,
            700,
            false,
            0.0,
            [255, 255, 255, 255],
        );
    }

    // Кнопка «+» новой вкладки
    let ntb = layout.new_tab_btn;
    hover_bg(painter, ntb, 100, ntb.contains(mx, my), [8.0; 4], &pal);
    let plus_s = 16.0;
    stroke_icon(
        painter,
        "tab",
        ntb.x + (ntb.width - plus_s) * 0.5,
        ntb.y + (ntb.height - plus_s) * 0.5,
        plus_s,
        1.8,
        pal.text,
    );

    // Кнопки окна встроены в ряд вкладок
    let min_b = layout.win_min_btn;
    let min_hover = min_b.contains(mx, my);
    hover_bg(painter, min_b, 500, min_hover, [0.0; 4], &pal);
    painter.fill_rect(
        min_b.x + (min_b.width - 10.0) * 0.5,
        min_b.y + min_b.height * 0.5,
        10.0,
        1.2,
        pal.text,
    );

    let max_b = layout.win_max_btn;
    let max_hover = max_b.contains(mx, my);
    hover_bg(painter, max_b, 501, max_hover, [0.0; 4], &pal);
    let rx = max_b.x + (max_b.width - 10.0) * 0.5;
    let ry = max_b.y + (max_b.height - 10.0) * 0.5;
    if state.is_maximized {
        painter.stroke_rounded_border(
            rx + 2.0,
            ry - 1.0,
            8.5,
            8.5,
            [0.0; 4],
            [1.2; 4],
            [pal.text; 4],
        );
        painter.fill_rect(
            rx - 0.5,
            ry + 1.5,
            8.5,
            8.5,
            if max_hover { pal.btn_hover } else { pal.tab_strip_bg },
        );
        painter.stroke_rounded_border(
            rx - 0.5,
            ry + 1.5,
            8.5,
            8.5,
            [0.0; 4],
            [1.2; 4],
            [pal.text; 4],
        );
    } else {
        painter.stroke_rounded_border(
            rx,
            ry,
            10.0,
            10.0,
            [2.0; 4],
            [1.2; 4],
            [pal.text; 4],
        );
    }

    let cls_b = layout.win_close_btn;
    let cls_hover = cls_b.contains(mx, my);
    let cls_p = motion::hover_progress(502, cls_hover);
    if cls_p > 0.01 {
        painter.fill_rect(
            cls_b.x,
            cls_b.y,
            cls_b.width,
            cls_b.height,
            with_alpha(pal.accent, cls_p),
        );
    }
    stroke_icon(
        painter,
        "close",
        cls_b.x + (cls_b.width - 12.0) * 0.5,
        cls_b.y + (cls_b.height - 12.0) * 0.5,
        12.0,
        1.6,
        if cls_hover { pal.on_primary } else { pal.text },
    );

    // 2. Панель навигации и закладок — фон панели
    painter.fill_rect(
        0.0,
        TAB_BAR_H,
        win_w,
        (layout.webpage_viewport.y - TAB_BAR_H).max(0.0),
        pal.toolbar_bg,
    );
    painter.fill_rect(
        0.0,
        layout.webpage_viewport.y - 1.0,
        win_w,
        1.0,
        pal.border,
    );

    draw_icon_btn(
        painter,
        layout.back_btn,
        icon_path("back"),
        active.can_go_back(),
        false,
        mx,
        my,
        &pal,
        10,
    );
    draw_icon_btn(
        painter,
        layout.fwd_btn,
        icon_path("forward"),
        active.can_go_forward(),
        false,
        mx,
        my,
        &pal,
        11,
    );
    if active.is_loading() {
        draw_icon_btn_sized(
            painter,
            layout.reload_btn,
            icon_path("close"),
            true,
            false,
            mx,
            my,
            &pal,
            12,
            16.0,
            1.8,
        );
    } else {
        draw_icon_btn(
            painter,
            layout.reload_btn,
            icon_path("reload"),
            true,
            false,
            mx,
            my,
            &pal,
            12,
        );
    }
    draw_icon_btn(
        painter,
        layout.home_btn,
        icon_path("home"),
        true,
        false,
        mx,
        my,
        &pal,
        13,
    );

    // 3. Адресная строка: 32 px, radius 8 px, фокус 2 px
    let ob = layout.omnibox_rect;
    let omni_focused = state.focus == ActiveFocus::Omnibox;
    painter.fill_rounded_rect(
        ob.x,
        ob.y,
        ob.width,
        ob.height,
        [OMNIBOX_RADIUS; 4],
        pal.omnibox_bg,
    );
    painter.stroke_rounded_border(
        ob.x,
        ob.y,
        ob.width,
        ob.height,
        [OMNIBOX_RADIUS; 4],
        [if omni_focused {
            OMNIBOX_FOCUS_WIDTH
        } else {
            1.0
        }; 4],
        [if omni_focused {
            pal.omnibox_focus_border
        } else {
            pal.border
        }; 4],
    );

    // Значок слева: фирменная F для about-страниц, замок/глобус/предупреждение
    let lb = layout.lock_btn;
    hover_bg(
        painter,
        lb,
        20,
        lb.contains(mx, my) || state.show_site_info,
        [6.0; 4],
        &pal,
    );
    let scheme = active.url.scheme.as_str();
    let editing = omni_focused && state.omnibox.text != active.url.to_string();
    if editing {
        stroke_icon(painter, "search", lb.x + 4.0, lb.y + 4.0, 16.0, 1.7, pal.muted);
    } else if scheme == "about" {
        let img = mark_image(dark);
        painter.draw_image(lb.x + 4.0, lb.y + 4.0, 16.0, 16.0, [0.0; 4], img, 1.0);
    } else if active.has_verified_connection() {
        painter.stroke_svg_icon(
            "M 7 11 L 17 11 L 17 20 L 7 20 Z M 9 11 L 9 7 A 3 3 0 0 1 15 7 L 15 11",
            lb.x + 4.0,
            lb.y + 4.0,
            16.0,
            24.0,
            1.8,
            pal.ok_green,
        );
    } else if scheme == "http" || active.is_loading() || active.loaded_from_cache {
        stroke_icon(painter, "globe", lb.x + 4.0, lb.y + 4.0, 16.0, 1.7, pal.muted);
    } else {
        stroke_icon(
            painter,
            "warning",
            lb.x + 4.0,
            lb.y + 4.0,
            16.0,
            1.7,
            pal.warning,
        );
    }

    let text_rect = Rect {
        x: ob.x + 30.0,
        y: ob.y + 2.0,
        width: (ob.width - 64.0).max(20.0),
        height: ob.height - 4.0,
    };
    if !omni_focused && matches!(scheme, "https" | "http") {
        address::display(painter, fonts, text_rect, &active.url, &state.omnibox.text, &pal);
    } else {
        draw_text_input(
            painter,
            fonts,
            state.omnibox,
            text_rect,
            ADDRESS_FONT_SIZE,
            omni_focused,
            state.caret_visible,
            s.omnibox_placeholder,
            &pal,
        );
    }

    // Звезда закладки внутри адресной строки
    let sb = layout.star_btn;
    hover_bg(painter, sb, 21, sb.contains(mx, my), [6.0; 4], &pal);
    let is_bm = state.storage.is_bookmarked(&active.url.to_string());
    stroke_icon(
        painter,
        "star",
        sb.x + 4.0,
        sb.y + 4.0,
        16.0,
        if is_bm { 2.0 } else { 1.7 },
        if is_bm {
            pal.link
        } else if sb.contains(mx, my) {
            pal.text
        } else {
            pal.muted
        },
    );

    // 4. Правые элементы панели навигации
    for (idx, (btn, label)) in [
        (layout.zoom_out_btn, String::from("−")),
        (layout.zoom_reset_btn, format!("{}%", (active.zoom * 100.0).round() as i32)),
        (layout.zoom_in_btn, String::from("+")),
    ]
    .into_iter()
    .enumerate()
    {
        if btn.width <= 0.0 {
            continue;
        }
        let hov = btn.contains(mx, my);
        let p = motion::hover_progress(30 + idx as u64, hov);
        painter.fill_rounded_rect(btn.x, btn.y, btn.width, btn.height, [6.0; 4], pal.omnibox_bg);
        if p > 0.01 {
            painter.fill_rounded_rect(
                btn.x,
                btn.y,
                btn.width,
                btn.height,
                [6.0; 4],
                with_alpha(pal.btn_hover, p),
            );
        }
        let tw = fonts.measure_text(&label, FONT_UI, 12.0, 500, false, 0.0);
        painter.draw_text(
            fonts,
            btn.x + (btn.width - tw) * 0.5,
            item_center_y(btn, 12.0),
            &label,
            FONT_UI,
            12.0,
            500,
            false,
            0.0,
            pal.text,
        );
    }

    draw_icon_btn(
        painter,
        layout.find_btn,
        icon_path("search"),
        true,
        state.show_find,
        mx,
        my,
        &pal,
        40,
    );
    let theme_path = if dark {
        "M 12 7 A 5 5 0 1 0 12 17 A 5 5 0 1 0 12 7 M 12 2 L 12 4 M 12 20 L 12 22 M 2 12 L 4 12 M 20 12 L 22 12"
    } else {
        "M 18 15 A 7 7 0 0 1 9 6 A 7 7 0 1 0 18 15 Z"
    };
    draw_icon_btn(
        painter,
        layout.theme_btn,
        theme_path,
        true,
        false,
        mx,
        my,
        &pal,
        41,
    );
    draw_icon_btn(
        painter,
        layout.devtools_btn,
        "M 8 7 L 3 12 L 8 17 M 16 7 L 21 12 L 16 17 M 14 5 L 10 19",
        true,
        state.show_devtools,
        mx,
        my,
        &pal,
        42,
    );

    let more = layout.menu_btn;
    let open = state.context_menu.is_some_and(|m| m.page.is_some());
    let menu_p = motion::hover_progress(43, more.contains(mx, my));
    if open {
        painter.fill_rounded_rect(
            more.x,
            more.y,
            more.width,
            more.height,
            [8.0; 4],
            pal.selection_bg,
        );
    } else if menu_p > 0.01 {
        painter.fill_rounded_rect(
            more.x,
            more.y,
            more.width,
            more.height,
            [8.0; 4],
            with_alpha(pal.btn_hover, menu_p),
        );
    }
    stroke_icon(
        painter,
        "menu",
        more.x + (more.width - NAV_ICON_SIZE) * 0.5,
        more.y + (more.height - NAV_ICON_SIZE) * 0.5,
        NAV_ICON_SIZE,
        1.8,
        if open { pal.link } else { pal.text },
    );

    // 5. Панель закладок (30 px): папка + подпись
    for (idx, (chip_r, _)) in layout.bookmark_chips.iter().enumerate() {
        let hov = chip_r.contains(mx, my);
        let p = motion::hover_progress(300 + idx as u64, hov);
        if p > 0.01 {
            painter.fill_rounded_rect(
                chip_r.x,
                chip_r.y,
                chip_r.width,
                chip_r.height,
                [6.0; 4],
                with_alpha(pal.btn_hover, p),
            );
        }
        stroke_icon(
            painter,
            "folder",
            chip_r.x + 7.0,
            chip_r.y + (chip_r.height - 16.0) * 0.5,
            16.0,
            1.7,
            if hov { pal.text } else { pal.muted },
        );
    }
    for (idx, (chip_r, _)) in layout.bookmark_chips.iter().enumerate() {
        if let Some(label) = layout.bookmark_labels.get(idx) {
            let tx = chip_r.x + 28.0;
            painter.push_clip(tx, chip_r.y, (chip_r.width - 34.0).max(4.0), chip_r.height);
            painter.draw_text(
                fonts,
                tx,
                item_center_y(*chip_r, 13.0),
                label,
                FONT_UI,
                13.0,
                500,
                false,
                0.0,
                pal.text,
            );
            painter.pop_clip();
        }
    }

    // 6. Полоса загрузки
    if active.is_loading() {
        let bar_w = win_w * 0.28;
        let pos = ((state.anim_phase * 0.9).fract()) * (win_w + bar_w) - bar_w;
        painter.fill_rect(pos, layout.webpage_viewport.y - 2.0, bar_w, 2.0, pal.active_line);
    }

    // 7. Вертикальная полоса прокрутки
    paint_scrollbar(painter, layout, active, (mx, my), dark);

    // 8. Док-панель инструментов разработчика
    if state.show_devtools && layout.devtools_rect.width > 0.0 {
        paint_devtools_panel(painter, fonts, layout, active, &state, &pal);
    }

    // 9. Плавающая панель поиска по странице (Ctrl+F)
    if let Some(label) = state.password_prompt_label.or(state.autofill_prompt_label) {
        let is_save = state.password_prompt_label.is_some();
        let br = layout.autofill_bar_rect;
        painter.draw_box_shadow(br.x, br.y, br.width, br.height, [10.0; 4], 0.0, 4.0, 10.0, 0.0, [0, 0, 0, 80]);
        painter.fill_rounded_rect(br.x, br.y, br.width, br.height, [10.0; 4], pal.panel_bg);
        painter.stroke_rounded_border(br.x, br.y, br.width, br.height, [10.0; 4], [1.0; 4], [pal.border; 4]);
        let max_tw = (layout.autofill_accept_btn.x - br.x - 16.0).max(40.0);
        let fitted = address::elide(label, false, |t| fonts.measure_text(t, FONT_UI, 12.0, 600, false, 0.0) <= max_tw);
        painter.draw_text(fonts, br.x + 12.0, item_center_y(br, 12.0), &fitted, FONT_UI, 12.0, 600, false, 0.0, pal.text);
        let ok_r = layout.autofill_accept_btn;
        let ok_txt = if is_save {
            if lang == crate::i18n::Language::Ru { "Сохр." } else { "Save" }
        } else if lang == crate::i18n::Language::Ru {
            "Встав."
        } else {
            "Fill"
        };
        painter.fill_rounded_rect(ok_r.x, ok_r.y, ok_r.width, ok_r.height, [6.0; 4], pal.accent);
        let otw = fonts.measure_text(ok_txt, FONT_UI, 11.5, 600, false, 0.0);
        painter.draw_text(fonts, ok_r.x + ((ok_r.width - otw) * 0.5).max(3.0), item_center_y(ok_r, 11.5), ok_txt, FONT_UI, 11.5, 600, false, 0.0, [255, 255, 255, 255]);
        let no_r = layout.autofill_dismiss_btn;
        let no_txt = if lang == crate::i18n::Language::Ru { "Нет" } else { "Skip" };
        painter.fill_rounded_rect(no_r.x, no_r.y, no_r.width, no_r.height, [6.0; 4], pal.omnibox_bg);
        let ntw = fonts.measure_text(no_txt, FONT_UI, 11.5, 600, false, 0.0);
        painter.draw_text(fonts, no_r.x + ((no_r.width - ntw) * 0.5).max(3.0), item_center_y(no_r, 11.5), no_txt, FONT_UI, 11.5, 600, false, 0.0, pal.text);
    }

    if state.show_find {
        let fb = layout.find_box_rect;
        painter.draw_box_shadow(
            fb.x,
            fb.y,
            fb.width,
            fb.height,
            [12.0; 4],
            0.0,
            4.0,
            12.0,
            0.0,
            [0, 0, 0, 90],
        );
        painter.fill_rounded_rect(fb.x, fb.y, fb.width, fb.height, [12.0; 4], pal.panel_bg);
        painter.stroke_rounded_border(
            fb.x,
            fb.y,
            fb.width,
            fb.height,
            [12.0; 4],
            [1.0; 4],
            [pal.border; 4],
        );

        draw_text_input(
            painter,
            fonts,
            state.find_input,
            Rect {
                x: fb.x + 12.0,
                y: fb.y + 4.0,
                width: fb.width - 156.0,
                height: fb.height - 8.0,
            },
            13.0,
            state.focus == ActiveFocus::FindBar,
            state.caret_visible,
            s.find_placeholder,
            &pal,
        );

        let count_str = if active.find_count() == 0 {
            String::from("0 / 0")
        } else {
            format!(
                "{} / {}",
                active.active_match.unwrap_or(0) + 1,
                active.find_count()
            )
        };
        painter.draw_text(
            fonts,
            fb.x + fb.width - 138.0,
            item_center_y(fb, 11.5),
            &count_str,
            FONT_MONO,
            11.5,
            400,
            false,
            0.0,
            pal.muted,
        );

        draw_icon_btn_sized(
            painter,
            layout.find_prev_btn,
            icon_path("up"),
            true,
            false,
            mx,
            my,
            &pal,
            500,
            14.0,
            1.8,
        );
        draw_icon_btn_sized(
            painter,
            layout.find_next_btn,
            icon_path("down"),
            true,
            false,
            mx,
            my,
            &pal,
            501,
            14.0,
            1.8,
        );
        draw_icon_btn_sized(
            painter,
            layout.find_close_btn,
            icon_path("close"),
            true,
            false,
            mx,
            my,
            &pal,
            502,
            14.0,
            1.8,
        );
    }

    // 10. Плавающая подсказка ссылки внизу слева
    paint_hovered_link_pill(painter, fonts, layout, active, dark, lang);

    // 11. Выпадающий список подсказок адресной строки
    if omni_focused && !layout.suggestion_rows.is_empty() {
        let first_r = layout.suggestion_rows[0].0;
        let total_h = (layout.suggestion_rows.len() as f32) * SUGGESTION_ROW_H;
        painter.draw_box_shadow(
            first_r.x,
            first_r.y,
            first_r.width,
            total_h,
            [10.0; 4],
            0.0,
            8.0,
            22.0,
            0.0,
            [0, 0, 0, 110],
        );
        painter.fill_rounded_rect(
            first_r.x,
            first_r.y,
            first_r.width,
            total_h,
            [10.0; 4],
            pal.panel_bg,
        );
        painter.stroke_rounded_border(
            first_r.x,
            first_r.y,
            first_r.width,
            total_h,
            [10.0; 4],
            [1.0; 4],
            [pal.border; 4],
        );

        for (i, (row_r, _)) in layout.suggestion_rows.iter().enumerate() {
            let selected = state.selected_suggestion == Some(i) || row_r.contains(mx, my);
            if selected {
                painter.fill_rounded_rect(
                    row_r.x + 4.0,
                    row_r.y + 3.0,
                    row_r.width - 8.0,
                    row_r.height - 6.0,
                    [8.0; 4],
                    pal.btn_hover,
                );
            }
            let Some((title, url)) = state.suggestions.get(i) else {
                continue;
            };
            let icon_x = row_r.x + 16.0;
            let icon_y = row_r.y + (row_r.height - SUGGESTION_ICON_SIZE) * 0.5;
            stroke_icon(
                painter,
                "globe",
                icon_x,
                icon_y,
                SUGGESTION_ICON_SIZE,
                1.8,
                if selected { pal.text } else { pal.muted },
            );
            let is_web = url.starts_with("http://") || url.starts_with("https://");
            let kind = if is_web { s.suggestion_site } else { s.suggestion_page };
            let cap_w = fonts.measure_text(kind, FONT_UI, 12.0, 500, false, 0.0);
            let cap_x = row_r.x + row_r.width - 16.0 - cap_w;
            let text_x = row_r.x + 46.0;
            let text_room = (cap_x - 14.0 - text_x).max(20.0);
            let title_w = fonts
                .measure_text(title, FONT_UI, 14.0, 500, false, 0.0)
                .min(text_room * 0.62);
            painter.push_clip(text_x, row_r.y, title_w.max(4.0), row_r.height);
            painter.draw_text(
                fonts,
                text_x,
                item_center_y(*row_r, 14.0),
                title,
                FONT_UI,
                14.0,
                if selected { 600 } else { 500 },
                false,
                0.0,
                pal.text,
            );
            painter.pop_clip();
            let preview_x = text_x + title_w + 10.0;
            let preview_room = (cap_x - 12.0 - preview_x).max(0.0);
            if preview_room > 12.0 {
                let preview = address::preview(url, fonts, preview_room, lang);
                painter.push_clip(preview_x, row_r.y, preview_room, row_r.height);
                painter.draw_text(
                    fonts,
                    preview_x,
                    item_center_y(*row_r, 13.0),
                    &preview,
                    FONT_UI,
                    13.0,
                    400,
                    false,
                    0.0,
                    pal.muted,
                );
                painter.pop_clip();
            }
            painter.draw_text(
                fonts,
                cap_x,
                item_center_y(*row_r, 12.0),
                kind,
                FONT_UI,
                12.0,
                500,
                false,
                0.0,
                pal.muted,
            );
        }
    }

    // 12. Панель данных сайта
    if state.show_site_info && let Some(panel) = state.panel {
        site_info::paint(painter, fonts, layout, &state, panel, &pal);
    }

    if let Some(cm) = state.context_menu {
        menu::paint(painter, fonts, cm, layout, &pal, (mx, my));
    }

    // 13. Всплывающие подсказки (задержка 160 мс)
    let tip = hovered_control(layout, &state, active);
    if let Some(label) = motion::update_tooltip(tip.map(|(id, label, _)| (id, label))) {
        if let Some((_, _, anchor)) = tip {
            paint_tooltip(painter, fonts, label, anchor, &pal);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_text_input(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    input: &TextInput,
    rect: Rect,
    font_size: f32,
    focused: bool,
    caret_visible: bool,
    placeholder: &str,
    pal: &UiPalette,
) {
    painter.push_clip(rect.x, rect.y, rect.width, rect.height);
    let base_y = text_baseline(fonts, rect, font_size);

    let positions = if focused {
        fonts.char_x_positions(&input.text, FONT_UI, font_size, 400, false, 0.0)
    } else {
        Vec::new()
    };
    let caret_px = positions.get(input.cursor).copied().unwrap_or(0.0);
    let total_width = positions.iter().copied().fold(0.0f32, f32::max);
    let show_start = input.anchor == 0 && input.cursor + 1 == positions.len();
    let scroll_x = if !focused || show_start {
        0.
    } else {
        let visible = (rect.width - 4.).max(1.);
        let max_offset = (total_width - visible).max(0.);
        input
            .viewport_x
            .get()
            .max(caret_px - visible)
            .min(caret_px)
            .clamp(0., max_offset)
    };
    input.viewport_x.set(scroll_x);

    if focused
        && let Some((s, e)) = input.selection_range()
    {
        for (x0, x1) in fonts.selection_spans(&input.text, s..e, FONT_UI, font_size, 400, false, 0.0)
        {
            let lo = rect.x + x0 - scroll_x;
            let hi = rect.x + x1 - scroll_x;
            painter.fill_rounded_rect(
                lo,
                rect.y + 3.0,
                (hi - lo).max(2.0),
                rect.height - 6.0,
                [3.0; 4],
                pal.selection_bg,
            );
        }
    }

    if input.text.is_empty() && !focused {
        painter.draw_text(
            fonts,
            rect.x,
            base_y,
            placeholder,
            FONT_UI,
            font_size,
            400,
            false,
            0.0,
            pal.muted,
        );
    } else {
        painter.draw_text(
            fonts,
            rect.x - scroll_x,
            base_y,
            if !focused && input.text.len() > 4096 {
                &input.text[..input.text.floor_char_boundary(4096)]
            } else {
                &input.text
            },
            FONT_UI,
            font_size,
            400,
            false,
            0.0,
            pal.text,
        );
    }

    if focused && caret_visible {
        let cx = rect.x + caret_px - scroll_x;
        painter.fill_rect(
            cx,
            rect.y + (rect.height - font_size) * 0.5,
            1.6,
            font_size + 2.0,
            pal.omnibox_focus_border,
        );
    }

    painter.pop_clip();
}

fn paint_devtools_panel(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    layout: &mut ChromeLayout,
    tab: &Tab,
    state: &ChromeRenderState<'_>,
    pal: &UiPalette,
) {
    let lang = state.storage.settings.language;
    let dark = state.storage.settings.dark_mode;
    let s = lang.strings();
    let dr = layout.devtools_rect;
    painter.fill_rect(dr.x, dr.y, dr.width, dr.height, pal.panel_bg);
    painter.fill_rect(dr.x, dr.y, 1.0, dr.height, pal.border);

    let now = std::time::Instant::now();
    let pending_net = tab.pending_total_net();
    let net_tab_label = if pending_net > 0 {
        std::borrow::Cow::Owned(format!("{} ({pending_net})", s.devtools_network))
    } else {
        std::borrow::Cow::Borrowed(s.devtools_network)
    };
    let (sources_lbl, app_lbl, a11y_lbl) = if lang == crate::i18n::Language::Ru {
        ("Код", "Данн.", "Дост.")
    } else {
        ("Sources", "App", "A11y")
    };
    let tabs: [(DevToolsTab, std::borrow::Cow<'_, str>); 7] = [
        (DevToolsTab::Elements, std::borrow::Cow::Borrowed(s.devtools_elements)),
        (DevToolsTab::Console, std::borrow::Cow::Borrowed(s.devtools_console)),
        (DevToolsTab::Network, net_tab_label),
        (DevToolsTab::Performance, std::borrow::Cow::Borrowed(s.devtools_perf)),
        (DevToolsTab::Sources, std::borrow::Cow::Borrowed(sources_lbl)),
        (DevToolsTab::Application, std::borrow::Cow::Borrowed(app_lbl)),
        (DevToolsTab::Accessibility, std::borrow::Cow::Borrowed(a11y_lbl)),
    ];
    for (i, (kind, label)) in tabs.iter().enumerate() {
        let br = layout.devtools_tab_btns[i];
        let active = state.devtools_tab == *kind;
        let hov = !active && br.contains(state.mouse_pos.0, state.mouse_pos.1);
        painter.fill_rounded_rect(
            br.x,
            br.y,
            br.width,
            br.height,
            [6.0; 4],
            if active {
                pal.selection_bg
            } else if hov {
                pal.btn_hover
            } else {
                pal.omnibox_bg
            },
        );
        let max_tw = (br.width - 6.0).max(8.0);
        let fitted = address::elide(label.as_ref(), false, |txt| {
            fonts.measure_text(txt, FONT_UI, 11.5, 600, false, 0.0) <= max_tw
        });
        let tw = fonts.measure_text(&fitted, FONT_UI, 11.5, 600, false, 0.0);
        let color = if active {
            pal.link
        } else if *kind == DevToolsTab::Network && pending_net > 0 {
            pal.warning
        } else {
            pal.text
        };
        painter.draw_text(
            fonts,
            br.x + ((br.width - tw) * 0.5).max(3.0),
            item_center_y(br, 11.5),
            &fitted,
            FONT_UI,
            11.5,
            600,
            false,
            0.0,
            color,
        );
    }

    let default_perf = perf::AppPerfState::default();
    let perf_state = state.perf_state.unwrap_or(&default_perf);
    perf::paint_strip(
        painter,
        fonts,
        layout.devtools_telemetry_strip,
        tab,
        perf_state,
        now,
        pal,
        lang,
    );

    let body_y = dr.y + 62.0;
    let body_h = (dr.height - 68.0).max(40.0);

    let info = tab.inspector(state.devtools_tab);
    match state.devtools_tab {
        DevToolsTab::Elements => {
            painter.push_clip(dr.x + 8.0, body_y, dr.width - 16.0, body_h);
            let mut y = body_y + 14.0;
            for (depth, element, text) in &info.rows {
                if y > body_y + body_h - 110.0 {
                    break;
                }
                let (size, weight, color) = if *element {
                    (11.5, 600, pal.link)
                } else {
                    (11.0, 400, pal.muted)
                };
                painter.draw_text(
                    fonts,
                    dr.x + 10. + *depth as f32 * 12.,
                    y,
                    text,
                    FONT_MONO,
                    size,
                    weight,
                    false,
                    0.,
                    color,
                );
                y += if *element { 15.5 } else { 15. };
            }
            if let Some(tag) = &info.node {
                let inspect_y = dr.y + dr.height - 108.0;
                painter.fill_rect(dr.x + 8., inspect_y, dr.width - 16., 1., pal.border);
                painter.draw_text(
                    fonts,
                    dr.x + 10.,
                    inspect_y + 18.,
                    &s.computed_css_label(tag),
                    FONT_MONO,
                    12.,
                    700,
                    false,
                    0.,
                    pal.link,
                );
                for (i, line) in info.computed.iter().enumerate() {
                    painter.draw_text(
                        fonts,
                        dr.x + 10.,
                        inspect_y + 36. + i as f32 * 16.5,
                        line,
                        FONT_MONO,
                        11.5,
                        400,
                        false,
                        0.,
                        pal.muted,
                    );
                }
            }
            painter.pop_clip();
        }
        DevToolsTab::Console => {
            let mut toolbar_btns = console::ConsoleToolbarRects::default();
            console::paint(
                painter,
                fonts,
                layout.devtools_console_toolbar,
                layout.devtools_console_rect,
                layout.devtools_console_scrollbar_track,
                &mut toolbar_btns,
                &mut layout.devtools_console_scrollbar_thumb,
                state.console_view,
                &info.console,
                state.mouse_pos,
                dark,
                pal,
                lang,
                state.focus == ActiveFocus::ConsoleOutput,
            );
            layout.devtools_console_copy_btn = toolbar_btns.copy_btn;
            layout.devtools_console_copy_all_btn = toolbar_btns.copy_all_btn;
            layout.devtools_console_clear_btn = toolbar_btns.clear_btn;

            let rr = layout.devtools_repl_rect;
            let repl_focused = state.focus == ActiveFocus::ConsoleRepl;
            painter.fill_rounded_rect(rr.x, rr.y, rr.width, rr.height, [6.0; 4], pal.omnibox_bg);
            painter.stroke_rounded_border(
                rr.x,
                rr.y,
                rr.width,
                rr.height,
                [6.0; 4],
                [if repl_focused {
                    OMNIBOX_FOCUS_WIDTH
                } else {
                    1.0
                }; 4],
                [if repl_focused {
                    pal.omnibox_focus_border
                } else {
                    pal.border
                }; 4],
            );
            painter.draw_text(
                fonts,
                rr.x + 7.0,
                rr.y + 19.0,
                ">",
                FONT_MONO,
                13.0,
                700,
                false,
                0.0,
                pal.link,
            );
            draw_text_input(
                painter,
                fonts,
                state.repl_input,
                Rect {
                    x: rr.x + 20.0,
                    y: rr.y + 2.0,
                    width: rr.width - 26.0,
                    height: rr.height - 4.0,
                },
                12.5,
                repl_focused,
                state.caret_visible,
                s.devtools_repl_placeholder,
                pal,
            );
        }
        DevToolsTab::Network => {
            painter.push_clip(dr.x + 8.0, body_y, dr.width - 16.0, body_h);
            let body = Rect { x: dr.x + 8., y: body_y, width: dr.width - 16., height: body_h };
            network::paint(
                painter,
                fonts,
                body,
                &info.network,
                tab.preserve_net_log(),
                tab.net_snapshot_elapsed_ms(now),
                state.network_view,
                &mut layout.devtools_network_hits,
                state.mouse_pos,
                pal,
                lang,
            );
            painter.pop_clip();
        }
        DevToolsTab::Performance => {
            painter.push_clip(dr.x + 8.0, body_y, dr.width - 16.0, body_h);
            let body = Rect { x: dr.x + 8., y: body_y, width: dr.width - 16., height: body_h };
            perf::paint_panel(
                painter,
                fonts,
                body,
                tab,
                info.perf.as_ref(),
                perf_state,
                &mut layout.devtools_perf_hits,
                state.mouse_pos,
                now,
                pal,
                lang,
            );
            painter.pop_clip();
        }
        DevToolsTab::Sources => {
            painter.push_clip(dr.x + 8.0, body_y, dr.width - 16.0, body_h);
            let body = Rect { x: dr.x + 8., y: body_y, width: dr.width - 16., height: body_h };
            sources::paint(
                painter,
                fonts,
                body,
                &info.sources,
                &info.breakpoints,
                info.pause_state.as_ref(),
                state.sources_view,
                &mut layout.devtools_sources_hits,
                state.mouse_pos,
                pal,
                lang,
            );
            painter.pop_clip();
        }
        DevToolsTab::Application => {
            painter.push_clip(dr.x + 8.0, body_y, dr.width - 16.0, body_h);
            let body = Rect { x: dr.x + 8., y: body_y, width: dr.width - 16., height: body_h };
            let site_usage = ferrum_net::SiteDataScope::site(&tab.url)
                .map(|sc| state.storage.origin_storage.storage_bytes(&sc))
                .unwrap_or((0, 0, 0));
            application::paint(
                painter,
                fonts,
                body,
                info.application.as_ref(),
                site_usage,
                state.app_view,
                &mut layout.devtools_app_hits,
                pal,
                lang,
            );
            painter.pop_clip();
        }
        DevToolsTab::Accessibility => {
            painter.push_clip(dr.x + 8.0, body_y, dr.width - 16.0, body_h);
            let body = Rect { x: dr.x + 8., y: body_y, width: dr.width - 16., height: body_h };
            a11y_panel::paint(
                painter,
                fonts,
                body,
                &info.a11y_rows,
                state.a11y_view,
                &mut layout.devtools_a11y_hits,
                pal,
                lang,
            );
            painter.pop_clip();
        }
    }
}
