//! Live DevTools Network (`Сеть`) inspector with real-time `Queued` / `Pending` /
//! `Streaming` / `Canceled` lifecycle visibility, initiator kind badges,
//! filter pills, `Clear` + `Preserve log` controls, mouse-wheel scrolling, and
//! click-to-pin request details.

use super::*;
use crate::assets::{FONT_MONO, FONT_UI};
use crate::i18n::{Language, format_bytes, format_duration_ms};
use crate::tab::{NetInitiatorKind, NetLogEntry, NetReqState};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetFilter {
    #[default]
    All,
    Pending,
    FetchXhr,
    JsCss,
    MediaImg,
}

impl NetFilter {
    pub const ALL: [NetFilter; 5] = [
        Self::All,
        Self::Pending,
        Self::FetchXhr,
        Self::JsCss,
        Self::MediaImg,
    ];

    pub fn matches(self, entry: &NetLogEntry) -> bool {
        match self {
            Self::All => true,
            Self::Pending => entry.state.is_active(),
            Self::FetchXhr => matches!(
                entry.kind,
                NetInitiatorKind::Fetch | NetInitiatorKind::Xhr | NetInitiatorKind::Beacon
            ),
            Self::JsCss => matches!(
                entry.kind,
                NetInitiatorKind::Script
                    | NetInitiatorKind::Module
                    | NetInitiatorKind::Style
                    | NetInitiatorKind::Worker
            ),
            Self::MediaImg => matches!(
                entry.kind,
                NetInitiatorKind::Image | NetInitiatorKind::Media | NetInitiatorKind::Font
            ),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct NetworkViewState {
    pub scroll: usize,
    pub pinned_id: Option<u64>,
    pub filter: NetFilter,
}

impl NetworkViewState {
    pub fn scroll_by(&mut self, delta_rows: isize, max_scroll: usize) -> bool {
        let next = if delta_rows < 0 {
            self.scroll.saturating_sub(delta_rows.unsigned_abs())
        } else {
            self.scroll.saturating_add(delta_rows as usize)
        }
        .min(max_scroll);
        if next != self.scroll {
            self.scroll = next;
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Default)]
pub struct DevToolsNetworkStore {
    tabs: HashMap<u32, NetworkViewState>,
}

impl DevToolsNetworkStore {
    pub fn get(&self, tab_id: u32) -> Option<&NetworkViewState> {
        self.tabs.get(&tab_id)
    }

    pub fn get_or_default_mut(&mut self, tab_id: u32) -> &mut NetworkViewState {
        self.tabs.entry(tab_id).or_default()
    }

    pub fn remove(&mut self, tab_id: u32) {
        self.tabs.remove(&tab_id);
    }
}

#[derive(Debug, Clone, Default)]
pub struct NetworkHitRects {
    pub clear_btn: Rect,
    pub preserve_btn: Rect,
    pub filter_btns: [(Rect, NetFilter); 5],
    pub row_hits: Vec<(Rect, u64)>,
    pub max_scroll: usize,
}

pub fn kind_tag(kind: NetInitiatorKind) -> &'static str {
    match kind {
        NetInitiatorKind::Document => "DOC",
        NetInitiatorKind::Style => "CSS",
        NetInitiatorKind::Script => "JS",
        NetInitiatorKind::Module => "MOD",
        NetInitiatorKind::Fetch => "FET",
        NetInitiatorKind::Xhr => "XHR",
        NetInitiatorKind::Beacon => "BCN",
        NetInitiatorKind::Image => "IMG",
        NetInitiatorKind::Font => "FNT",
        NetInitiatorKind::Media => "MED",
        NetInitiatorKind::Worker => "WRK",
        NetInitiatorKind::Iframe => "FRM",
        NetInitiatorKind::Preload => "PRE",
        NetInitiatorKind::Other => "OTH",
    }
}

fn live_duration_ms(entry: &NetLogEntry, snapshot_elapsed_ms: u64) -> u64 {
    if entry.state.is_active() {
        entry.duration_ms.saturating_add(snapshot_elapsed_ms)
    } else {
        entry.duration_ms
    }
}

fn columns(
    entry: &NetLogEntry,
    lang: Language,
    pal: &UiPalette,
    snapshot_elapsed_ms: u64,
) -> (String, [u8; 4], String, [u8; 4], String, [u8; 4]) {
    let s = lang.strings();
    let (status, status_color) = match entry.state {
        NetReqState::Queued | NetReqState::Pending => {
            (s.net_pending_badge.to_owned(), pal.warning)
        }
        NetReqState::Streaming => {
            let code = if entry.status > 0 { entry.status } else { 200 };
            (format!("{code}…"), pal.link)
        }
        NetReqState::Canceled => (s.net_canceled_badge.to_owned(), pal.muted),
        NetReqState::Opaque => (String::from("—"), pal.muted),
        NetReqState::Failed => {
            let label = if entry.status >= 400 {
                entry.status.to_string()
            } else {
                s.net_err_badge.to_owned()
            };
            (label, pal.danger)
        }
        NetReqState::Done => {
            if entry.status == 0 {
                let label = if entry.content_type.is_empty() {
                    String::from("—")
                } else {
                    s.net_err_badge.to_owned()
                };
                let c = if entry.content_type.is_empty() {
                    pal.muted
                } else {
                    pal.danger
                };
                (label, c)
            } else if entry.from_cache && entry.transfer_size > 0 {
                (String::from("304"), pal.link)
            } else {
                let c = if entry.status >= 400 {
                    pal.danger
                } else if entry.from_cache {
                    pal.link
                } else {
                    pal.ok_green
                };
                (entry.status.to_string(), c)
            }
        }
    };

    let streamed_bytes = entry.encoded_body_size.max(entry.size_bytes) as u64;
    let (size, size_color) = match entry.state {
        NetReqState::Queued | NetReqState::Pending => (String::from("—"), pal.muted),
        NetReqState::Streaming => (format_bytes(lang, streamed_bytes), pal.link),
        NetReqState::Canceled => {
            if streamed_bytes > 0 {
                (format_bytes(lang, streamed_bytes), pal.muted)
            } else {
                (String::from("—"), pal.muted)
            }
        }
        NetReqState::Opaque => (String::from("—"), pal.muted),
        NetReqState::Failed if entry.status == 0 => (String::from("—"), pal.muted),
        NetReqState::Failed | NetReqState::Done => {
            if entry.from_cache && entry.transfer_size == 0 {
                (s.net_cache_badge.to_owned(), pal.link)
            } else if entry.from_cache || entry.status == 0 {
                (String::from("—"), pal.muted)
            } else {
                (format_bytes(lang, entry.encoded_body_size as u64), pal.text)
            }
        }
    };

    let dur = format_duration_ms(lang, live_duration_ms(entry, snapshot_elapsed_ms));
    let dur_color = if entry.state.is_active() {
        pal.warning
    } else {
        pal.muted
    };
    (status, status_color, size, size_color, dur, dur_color)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint(
    p: &mut Painter,
    fonts: &mut FontSystem,
    area: Rect,
    entries: &[NetLogEntry],
    preserve_log: bool,
    snapshot_elapsed_ms: u64,
    view: Option<&NetworkViewState>,
    hits: &mut NetworkHitRects,
    mouse: (f32, f32),
    pal: &UiPalette,
    lang: Language,
) {
    *hits = NetworkHitRects::default();
    let s = lang.strings();
    let default_view = NetworkViewState::default();
    let view = view.unwrap_or(&default_view);
    let left = area.x + 4.0;
    let right = area.right() - 8.0;

    let draw_pill = |p: &mut Painter,
                     fonts: &mut FontSystem,
                     x: f32,
                     y: f32,
                     h: f32,
                     text: &str,
                     active: bool,
                     mouse: (f32, f32)|
     -> Rect {
        let tw = fonts.measure_text(text, FONT_UI, 11.0, 600, false, 0.0);
        let w = (tw + 14.0).ceil();
        let r = Rect {
            x,
            y,
            width: w,
            height: h,
        };
        let hov = r.contains(mouse.0, mouse.1);
        let bg = if active {
            pal.selection_bg
        } else if hov {
            pal.btn_hover
        } else {
            pal.omnibox_bg
        };
        p.fill_rounded_rect(r.x, r.y, r.width, r.height, [5.0; 4], bg);
        p.stroke_rounded_border(
            r.x,
            r.y,
            r.width,
            r.height,
            [5.0; 4],
            [1.0; 4],
            [if active { pal.active_line } else { pal.border }; 4],
        );
        let pill_base_y = text_baseline(fonts, r, 11.0);
        p.draw_text(
            fonts,
            r.x + 7.0,
            pill_base_y,
            text,
            FONT_UI,
            11.0,
            600,
            false,
            0.0,
            if active { pal.link } else { pal.text },
        );
        r
    };

    // 1. Mini-toolbar: Clear, Preserve log, and active/total counter.
    let tb_y = area.y + 2.0;
    hits.clear_btn = draw_pill(
        p,
        fonts,
        left,
        tb_y,
        22.0,
        s.devtools_console_clear,
        false,
        mouse,
    );
    hits.preserve_btn = draw_pill(
        p,
        fonts,
        hits.clear_btn.right() + 5.0,
        tb_y,
        22.0,
        s.net_preserve_log,
        preserve_log,
        mouse,
    );

    let active_count = entries.iter().filter(|e| e.state.is_active()).count();
    let count_str = s.net_active_total_label(active_count, entries.len());
    let count_w = fonts.measure_text(&count_str, FONT_MONO, 10.5, 500, false, 0.0);
    let count_x = (right - count_w).max(hits.preserve_btn.right() + 6.0);
    p.draw_text(
        fonts,
        count_x,
        tb_y + 15.0,
        &count_str,
        FONT_MONO,
        10.5,
        500,
        false,
        0.0,
        if active_count > 0 {
            pal.warning
        } else {
            pal.muted
        },
    );

    // 2. Filter pills row.
    let fb_y = tb_y + 26.0;
    let mut fx = left;
    let filter_labels = [
        (NetFilter::All, s.net_filter_all),
        (NetFilter::Pending, s.net_filter_pending),
        (NetFilter::FetchXhr, "XHR"),
        (NetFilter::JsCss, "JS/CSS"),
        (NetFilter::MediaImg, "IMG/MED"),
    ];
    for (idx, (flt, caption)) in filter_labels.into_iter().enumerate() {
        let r = draw_pill(
            p,
            fonts,
            fx,
            fb_y,
            19.0,
            caption,
            view.filter == flt,
            mouse,
        );
        hits.filter_btns[idx] = (r, flt);
        fx = r.right() + 4.0;
    }

    // 3. Column headings.
    let head_y = fb_y + 22.0;
    let kind_x = left + 44.0;
    let name_x = left + 80.0;
    let size_end = right - 58.0;
    let name_width = (size_end - 56.0 - name_x).max(16.0);

    let mono_label =
        |p: &mut Painter, fonts: &mut FontSystem, x: f32, y: f32, value: &str, color, end: bool| {
            let dx = if end {
                fonts.measure_text(value, FONT_MONO, 10.5, 400, false, 0.0)
            } else {
                0.0
            };
            p.draw_text(
                fonts,
                x - dx,
                y,
                value,
                FONT_MONO,
                10.5,
                400,
                false,
                0.0,
                color,
            );
        };

    for (x, heading, end) in [
        (left, s.net_col_status, false),
        (kind_x, s.net_col_kind, false),
        (name_x, s.net_col_resource, false),
        (size_end, s.net_col_size, true),
        (right, s.net_col_time, true),
    ] {
        mono_label(p, fonts, x, head_y + 12.0, heading, pal.muted, end);
    }
    let sep_y = head_y + 17.0;
    p.fill_rect(area.x, sep_y, area.width, 1.0, pal.border);

    let filtered: Vec<&NetLogEntry> = entries
        .iter()
        .rev()
        .filter(|e| view.filter.matches(e))
        .collect();

    if filtered.is_empty() {
        mono_label(p, fonts, left, sep_y + 24.0, s.net_empty, pal.muted, false);
        return;
    }

    let details = area.height >= 210.0;
    let bottom = area.bottom() - if details { 76.0 } else { 0.0 };
    let list_top = sep_y + 2.0;
    let list_h = (bottom - list_top).max(20.0);
    let row_h = 20.0f32;
    let visible_rows = ((list_h / row_h).floor() as usize).max(1);
    let max_scroll = filtered.len().saturating_sub(visible_rows);
    hits.max_scroll = max_scroll;
    let scroll = view.scroll.min(max_scroll);

    let mut y = list_top;
    let mut hovered_entry: Option<&NetLogEntry> = None;
    for entry in filtered.iter().copied().skip(scroll).take(visible_rows) {
        if y + row_h > bottom + 0.5 {
            break;
        }
        let row_rect = Rect {
            x: area.x,
            y,
            width: area.width - 6.0,
            height: row_h,
        };
        if entry.id != 0 {
            hits.row_hits.push((row_rect, entry.id));
        }
        let is_pinned = entry.id != 0 && view.pinned_id == Some(entry.id);
        let is_hov = row_rect.contains(mouse.0, mouse.1);
        if is_hov {
            hovered_entry = Some(entry);
        }
        if is_pinned {
            p.fill_rounded_rect(
                row_rect.x,
                row_rect.y,
                row_rect.width,
                row_rect.height,
                [4.0; 4],
                pal.selection_bg,
            );
            p.fill_rect(
                row_rect.x,
                row_rect.y + 2.0,
                2.0,
                row_rect.height - 4.0,
                pal.active_line,
            );
        } else if is_hov {
            p.fill_rounded_rect(
                row_rect.x,
                row_rect.y,
                row_rect.width,
                row_rect.height,
                [4.0; 4],
                pal.btn_hover,
            );
        }

        let (code, code_color, size, size_color, time, time_color) =
            columns(entry, lang, pal, snapshot_elapsed_ms);
        let line = y + row_h * 0.5 + 3.8;

        if entry.state.is_active() {
            let badge_w = (fonts.measure_text(&code, FONT_MONO, 10.0, 600, false, 0.0) + 6.0)
                .min(40.0);
            p.fill_rounded_rect(
                left - 2.0,
                y + 2.5,
                badge_w,
                row_h - 5.0,
                [3.5; 4],
                [code_color[0], code_color[1], code_color[2], 34],
            );
            p.draw_text(
                fonts,
                left + 1.0,
                line,
                &code,
                FONT_MONO,
                10.0,
                600,
                false,
                0.0,
                code_color,
            );
        } else {
            mono_label(p, fonts, left, line, &code, code_color, false);
        }

        mono_label(p, fonts, kind_x, line, kind_tag(entry.kind), pal.muted, false);

        let raw = entry.url.split(['?', '#']).next().unwrap_or_default();
        let leaf = raw
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .filter(|seg| !seg.is_empty())
            .unwrap_or(raw);
        let decorated = if entry.is_subframe {
            format!("↳ {}", crate::storage::links::text(leaf, 180))
        } else {
            crate::storage::links::text(leaf, 180)
        };
        let name = address::elide(&decorated, false, |text| {
            fonts.measure_text(text, FONT_MONO, 10.5, 400, false, 0.0) <= name_width
        });
        mono_label(
            p,
            fonts,
            name_x,
            line,
            &name,
            if entry.state == NetReqState::Canceled {
                pal.muted
            } else {
                pal.text
            },
            false,
        );
        mono_label(p, fonts, size_end, line, &size, size_color, true);
        mono_label(p, fonts, right, line, &time, time_color, true);
        y += row_h;
    }

    // Thin scrollbar indicator when filtered list overflows viewport.
    if filtered.len() > visible_rows {
        let track_h = list_h;
        let thumb_h = ((visible_rows as f32 / filtered.len() as f32) * track_h)
            .max(18.0)
            .min(track_h);
        let frac = if max_scroll == 0 {
            0.0
        } else {
            scroll as f32 / max_scroll as f32
        };
        let thumb_y = list_top + frac * (track_h - thumb_h);
        p.fill_rounded_rect(
            area.right() - 4.0,
            thumb_y,
            3.0,
            thumb_h,
            [1.5; 4],
            pal.border,
        );
    }

    // 4. Details footer (hovered -> pinned matching filter -> newest visible).
    let pinned_entry = view
        .pinned_id
        .and_then(|id| entries.iter().find(|e| e.id == id))
        .filter(|e| view.filter.matches(e));
    if details
        && let Some(entry) = hovered_entry
            .or(pinned_entry)
            .or_else(|| filtered.first().copied())
    {
        p.fill_rect(area.x, bottom + 2.0, area.width, 1.0, pal.border);
        let addr = crate::storage::links::display_address(&entry.url, lang);
        let sub_tag = if entry.is_subframe { " [iframe]" } else { "" };
        let line1 = format!("{} [{}]{} {}", entry.method, kind_tag(entry.kind), sub_tag, addr);

        let opaque = entry.state == NetReqState::Opaque
            || (entry.state == NetReqState::Done
                && entry.status == 0
                && entry.content_type.is_empty());
        let line2 = match entry.state {
            NetReqState::Queued | NetReqState::Pending => s.net_state_pending.to_owned(),
            NetReqState::Streaming => {
                let mime = entry.content_type.split(';').next().unwrap_or_default();
                if mime.is_empty() {
                    s.net_state_streaming.to_owned()
                } else {
                    format!("{} · {mime}", s.net_state_streaming)
                }
            }
            NetReqState::Canceled => s.net_state_canceled.to_owned(),
            _ if opaque => s.net_opaque_response.to_owned(),
            _ if entry.from_cache && entry.transfer_size == 0 => s.net_local_copy.to_owned(),
            _ if entry.from_cache => s.net_revalidated.to_owned(),
            _ => {
                let mime = entry.content_type.split(';').next().unwrap_or_default();
                if mime.is_empty() {
                    s.net_incomplete.to_owned()
                } else {
                    crate::storage::links::text(mime, 120)
                }
            }
        };

        let dur_str = format_duration_ms(lang, live_duration_ms(entry, snapshot_elapsed_ms));
        let line3 = match entry.state {
            NetReqState::Queued | NetReqState::Pending => dur_str,
            NetReqState::Streaming => format!(
                "{} · {}",
                format_bytes(lang, entry.encoded_body_size.max(entry.size_bytes) as u64),
                dur_str
            ),
            NetReqState::Canceled => format!("{} · {}", s.net_state_canceled, dur_str),
            _ if opaque => s.net_opaque_hidden.to_owned(),
            _ if entry.status == 0 => format!("{} · {}", s.net_incomplete, dur_str),
            _ => format!(
                "{} · {}",
                s.net_after_decoding_label(&format_bytes(lang, entry.size_bytes as u64)),
                dur_str
            ),
        };

        for (i, text) in [line1, line2, line3].iter().enumerate() {
            let value = address::elide(text, false, |v| {
                fonts.measure_text(v, FONT_MONO, 10.5, 400, false, 0.0) <= right - left
            });
            mono_label(
                p,
                fonts,
                left,
                bottom + 19.0 + i as f32 * 18.5,
                &value,
                if i == 0 { pal.text } else { pal.muted },
                false,
            );
        }
    }
}
