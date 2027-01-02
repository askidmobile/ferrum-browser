//! DevTools `Sources` panel (`APP-11` / `P0-05`): loaded scripts list, line-numbered
//! source viewer with breakpoint gutter markers, execution controls (Pause, Resume,
//! Step Over, Step Into, Step Out), call stack frames, and scope inspector.

use super::*;
use crate::assets::{FONT_MONO, FONT_UI};
use crate::i18n::Language;
use crate::tab::inspector::{BreakpointSummary, PauseSummary, SourceSummary};

#[inline]
fn item_center_y(rect: Rect, font_size: f32) -> f32 {
    rect.y + rect.height * 0.5 + font_size * 0.36
}

#[derive(Debug, Clone, Default)]
pub struct SourcesViewState {
    pub selected_url: Option<String>,
    pub scroll: usize,
}

#[derive(Debug, Clone, Default)]
pub struct DevToolsSourcesStore {
    per_tab: std::collections::HashMap<u32, SourcesViewState>,
}

impl DevToolsSourcesStore {
    pub fn get(&self, tab_id: u32) -> Option<&SourcesViewState> {
        self.per_tab.get(&tab_id)
    }

    pub fn get_or_default_mut(&mut self, tab_id: u32) -> &mut SourcesViewState {
        self.per_tab.entry(tab_id).or_default()
    }

    pub fn remove_tab(&mut self, tab_id: u32) {
        self.per_tab.remove(&tab_id);
    }
}

#[derive(Debug, Clone, Default)]
pub struct SourcesHitRects {
    pub pause_btn: Rect,
    pub resume_btn: Rect,
    pub step_over_btn: Rect,
    pub step_into_btn: Rect,
    pub step_out_btn: Rect,
    pub source_rows: Vec<(Rect, String)>,
    pub line_rows: Vec<(Rect, String, u32)>,
    pub max_scroll: usize,
}

#[allow(clippy::too_many_arguments)]
pub fn paint(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    body: Rect,
    sources: &[SourceSummary],
    breakpoints: &[BreakpointSummary],
    pause: Option<&PauseSummary>,
    view: Option<&SourcesViewState>,
    hits: &mut SourcesHitRects,
    mouse_pos: (f32, f32),
    pal: &UiPalette,
    lang: Language,
) {
    *hits = SourcesHitRects::default();
    let is_ru = lang == Language::Ru;

    // 1. Execution control toolbar
    let tb_h = 26.0;
    let labels: [(u8, &str); 5] = if is_ru {
        [
            (0, "Пауза"),
            (1, "Дальше"),
            (2, "Через"),
            (3, "Внутрь"),
            (4, "Наружу"),
        ]
    } else {
        [
            (0, "Pause"),
            (1, "Resume"),
            (2, "Over"),
            (3, "Into"),
            (4, "Out"),
        ]
    };
    let bw = ((body.width - 16.0) / 5.0).max(36.0);
    for (i, (cmd, label)) in labels.iter().enumerate() {
        let r = Rect {
            x: body.x + (i as f32) * (bw + 4.0),
            y: body.y + 4.0,
            width: (bw - 2.0).max(24.0),
            height: tb_h - 4.0,
        };
        let hov = r.contains(mouse_pos.0, mouse_pos.1);
        let active_pause = pause.is_some() && *cmd == 1;
        painter.fill_rounded_rect(
            r.x,
            r.y,
            r.width,
            r.height,
            [4.0; 4],
            if active_pause {
                pal.selection_bg
            } else if hov {
                pal.btn_hover
            } else {
                pal.omnibox_bg
            },
        );
        let tw = fonts.measure_text(label, FONT_UI, 10.5, 600, false, 0.0);
        painter.draw_text(
            fonts,
            r.x + ((r.width - tw) * 0.5).max(3.0),
            item_center_y(r, 10.5),
            label,
            FONT_UI,
            10.5,
            600,
            false,
            0.0,
            if active_pause { pal.link } else { pal.text },
        );
        match cmd {
            0 => hits.pause_btn = r,
            1 => hits.resume_btn = r,
            2 => hits.step_over_btn = r,
            3 => hits.step_into_btn = r,
            _ => hits.step_out_btn = r,
        }
    }

    let mut y = body.y + tb_h + 6.0;

    // 2. Loaded scripts strip
    let header_src = if is_ru {
        format!("Скрипты ({})", sources.len())
    } else {
        format!("Scripts ({})", sources.len())
    };
    painter.draw_text(
        fonts,
        body.x + 2.0,
        y + 10.0,
        &header_src,
        FONT_UI,
        11.0,
        700,
        false,
        0.0,
        pal.muted,
    );
    y += 16.0;

    let selected_url = view
        .and_then(|v| v.selected_url.as_deref())
        .filter(|u| sources.iter().any(|s| s.url == *u))
        .or_else(|| pause.map(|p| p.url.as_str()))
        .or_else(|| sources.first().map(|s| s.url.as_str()));

    if sources.is_empty() {
        let empty = if is_ru {
            "Загруженные JS-скрипты появятся здесь после включения отладчика."
        } else {
            "Loaded JS scripts will appear here after the debugger attaches."
        };
        painter.draw_text(
            fonts,
            body.x + 4.0,
            y + 12.0,
            empty,
            FONT_UI,
            11.0,
            400,
            false,
            0.0,
            pal.muted,
        );
        return;
    }

    for src in sources.iter().take(5) {
        let r = Rect {
            x: body.x,
            y,
            width: body.width,
            height: 18.0,
        };
        let is_sel = selected_url == Some(src.url.as_str());
        if is_sel {
            painter.fill_rounded_rect(r.x, r.y, r.width, r.height, [3.0; 4], pal.selection_bg);
        } else if r.contains(mouse_pos.0, mouse_pos.1) {
            painter.fill_rounded_rect(r.x, r.y, r.width, r.height, [3.0; 4], pal.btn_hover);
        }
        let short = src.url.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(&src.url);
        let badge = if src.has_source_map {
            format!("{short} [map] ({})", src.lines)
        } else {
            format!("{short} ({})", src.lines)
        };
        let fitted = address::elide(&badge, false, |t| {
            fonts.measure_text(t, FONT_MONO, 10.5, 400, false, 0.0) <= body.width - 10.0
        });
        painter.draw_text(
            fonts,
            r.x + 4.0,
            item_center_y(r, 10.5),
            &fitted,
            FONT_MONO,
            10.5,
            if is_sel { 700 } else { 400 },
            false,
            0.0,
            if is_sel { pal.link } else { pal.text },
        );
        hits.source_rows.push((r, src.url.clone()));
        y += 19.0;
    }

    // Divider
    y += 4.0;
    painter.fill_rect(body.x, y, body.width, 1.0, pal.border);
    y += 6.0;

    // 3. Code view (reserve bottom 128px for call stack / scopes)
    let inspector_h = 128.0_f32.min((body.bottom() - y) * 0.4);
    let code_bottom = (body.bottom() - inspector_h - 6.0).max(y + 20.0);
    let line_h = 15.0;
    let visible_lines = ((code_bottom - y) / line_h).floor().max(1.0) as usize;

    if let Some(sel) = selected_url
        && let Some(src) = sources.iter().find(|s| s.url == sel)
    {
        let scroll = view.map_or(0, |v| v.scroll);
        hits.max_scroll = src.preview.len().saturating_sub(visible_lines);
        let start = scroll.min(hits.max_scroll);
        for &(ln, ref text) in src.preview.iter().skip(start).take(visible_lines) {
            let r = Rect {
                x: body.x,
                y,
                width: body.width,
                height: line_h,
            };
            let is_paused_line = pause.is_some_and(|p| p.url == src.url && p.line == ln);
            let has_bp = breakpoints
                .iter()
                .any(|bp| bp.enabled && bp.url == src.url && bp.line == ln);
            if is_paused_line {
                painter.fill_rect(r.x, r.y, r.width, r.height, pal.selection_bg);
            }
            if has_bp {
                painter.fill_rounded_rect(r.x + 2.0, r.y + 4.0, 7.0, 7.0, [3.5; 4], [222, 16, 62, 255]);
            }
            let ln_str = format!("{ln:>4}");
            painter.draw_text(
                fonts,
                r.x + 11.0,
                item_center_y(r, 10.5),
                &ln_str,
                FONT_MONO,
                10.5,
                400,
                false,
                0.0,
                pal.muted,
            );
            let code_fit = address::elide(text, false, |t| {
                fonts.measure_text(t, FONT_MONO, 10.5, 400, false, 0.0) <= (body.width - 48.0).max(20.0)
            });
            painter.draw_text(
                fonts,
                r.x + 44.0,
                item_center_y(r, 10.5),
                &code_fit,
                FONT_MONO,
                10.5,
                400,
                false,
                0.0,
                pal.text,
            );
            hits.line_rows.push((r, src.url.clone(), ln));
            y += line_h;
        }
    }

    // 4. Call stack & Scope inspector
    let mut sy = code_bottom + 2.0;
    painter.fill_rect(body.x, sy, body.width, 1.0, pal.border);
    sy += 12.0;
    if let Some(p) = pause {
        let hdr = if is_ru {
            format!("Пауза: {} @ {}:{}", p.reason, p.line, p.column)
        } else {
            format!("Paused: {} @ {}:{}", p.reason, p.line, p.column)
        };
        painter.draw_text(fonts, body.x + 2.0, sy, &hdr, FONT_UI, 11.0, 700, false, 0.0, pal.warning);
        sy += 15.0;
        for frame in p.frames.iter().take(3) {
            if sy > body.bottom() - 8.0 {
                break;
            }
            let fitted = address::elide(frame, false, |t| {
                fonts.measure_text(t, FONT_MONO, 10.5, 400, false, 0.0) <= body.width - 8.0
            });
            painter.draw_text(fonts, body.x + 4.0, sy, &fitted, FONT_MONO, 10.5, 600, false, 0.0, pal.link);
            sy += 13.5;
        }
        for (scope_name, entries) in p.scopes.iter().take(2) {
            if sy > body.bottom() - 8.0 {
                break;
            }
            painter.draw_text(
                fonts,
                body.x + 4.0,
                sy,
                scope_name,
                FONT_UI,
                10.5,
                700,
                false,
                0.0,
                pal.muted,
            );
            sy += 13.0;
            for (k, v) in entries.iter().take(4) {
                if sy > body.bottom() - 4.0 {
                    break;
                }
                let line = format!("  {k} = {v}");
                let fitted = address::elide(&line, false, |t| {
                    fonts.measure_text(t, FONT_MONO, 10.0, 400, false, 0.0) <= body.width - 8.0
                });
                painter.draw_text(fonts, body.x + 4.0, sy, &fitted, FONT_MONO, 10.0, 400, false, 0.0, pal.text);
                sy += 12.5;
            }
        }
    } else {
        let info_txt = if is_ru {
            format!("Точек останова: {} · клик по строке — переключить", breakpoints.len())
        } else {
            format!("Breakpoints: {} · click a line to toggle", breakpoints.len())
        };
        painter.draw_text(fonts, body.x + 2.0, sy, &info_txt, FONT_UI, 10.5, 400, false, 0.0, pal.muted);
    }
}
