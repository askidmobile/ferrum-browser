//! DevTools `Accessibility` inspector panel (`APP-11`): displays the live
//! `ferrum_layout::A11yTree` (roles, accessible names, ARIA states, and bounds).

use super::*;
use crate::assets::{FONT_MONO, FONT_UI};
use crate::i18n::Language;
use crate::tab::inspector::A11ySummaryRow;

#[inline]
fn item_center_y(rect: Rect, font_size: f32) -> f32 {
    rect.y + rect.height * 0.5 + font_size * 0.36
}

#[derive(Debug, Clone, Default)]
pub struct A11yViewState {
    pub scroll: usize,
}

#[derive(Debug, Clone, Default)]
pub struct DevToolsA11yStore {
    per_tab: std::collections::HashMap<u32, A11yViewState>,
}

impl DevToolsA11yStore {
    pub fn get(&self, tab_id: u32) -> Option<&A11yViewState> {
        self.per_tab.get(&tab_id)
    }

    pub fn get_or_default_mut(&mut self, tab_id: u32) -> &mut A11yViewState {
        self.per_tab.entry(tab_id).or_default()
    }

    pub fn remove_tab(&mut self, tab_id: u32) {
        self.per_tab.remove(&tab_id);
    }
}

#[derive(Debug, Clone, Default)]
pub struct A11yHitRects {
    pub max_scroll: usize,
}

#[allow(clippy::too_many_arguments)]
pub fn paint(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    body: Rect,
    rows: &[A11ySummaryRow],
    view: Option<&A11yViewState>,
    hits: &mut A11yHitRects,
    pal: &UiPalette,
    lang: Language,
) {
    *hits = A11yHitRects::default();
    let is_ru = lang == Language::Ru;
    let hdr = if is_ru {
        format!("Дерево доступности ({} узлов)", rows.len())
    } else {
        format!("Accessibility Tree ({} nodes)", rows.len())
    };
    painter.draw_text(
        fonts,
        body.x + 2.0,
        body.y + 12.0,
        &hdr,
        FONT_UI,
        11.0,
        700,
        false,
        0.0,
        pal.muted,
    );
    let list_top = body.y + 20.0;
    painter.fill_rect(body.x, list_top - 2.0, body.width, 1.0, pal.border);

    if rows.is_empty() {
        let empty = if is_ru {
            "Узлы доступности отсутствуют."
        } else {
            "No accessibility nodes found."
        };
        painter.draw_text(
            fonts,
            body.x + 4.0,
            list_top + 16.0,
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

    let row_h = 16.0;
    let visible = ((body.bottom() - list_top) / row_h).floor().max(1.0) as usize;
    hits.max_scroll = rows.len().saturating_sub(visible);
    let start = view.map_or(0, |v| v.scroll).min(hits.max_scroll);

    let mut y = list_top;
    for row in rows.iter().skip(start).take(visible) {
        let r = Rect {
            x: body.x,
            y,
            width: body.width,
            height: row_h,
        };
        let indent = (row.depth.min(12) as f32) * 10.0;
        let mut line = row.role.clone();
        if !row.name.is_empty() {
            line.push_str(" \"");
            line.push_str(&row.name);
            line.push('"');
        }
        if !row.states.is_empty() {
            line.push_str(" [");
            line.push_str(&row.states);
            line.push(']');
        }
        if !row.bounds.is_empty() {
            line.push(' ');
            line.push_str(&row.bounds);
        }
        let max_w = (body.width - indent - 6.0).max(24.0);
        let fitted = address::elide(&line, false, |t| {
            fonts.measure_text(t, FONT_MONO, 10.5, 400, false, 0.0) <= max_w
        });
        painter.draw_text(
            fonts,
            r.x + 4.0 + indent,
            item_center_y(r, 10.5),
            &fitted,
            FONT_MONO,
            10.5,
            400,
            false,
            0.0,
            if row.depth == 0 { pal.link } else { pal.text },
        );
        y += row_h;
    }
}
