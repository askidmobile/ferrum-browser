//! DevTools Console layout, soft line wrapping, text selection, clipboard
//! extraction, scrolling, and dark/light theme painting.

use super::{UiPalette, address, motion};
use crate::assets::{FONT_MONO, FONT_UI, icon_path};
use crate::i18n::Language;
use ferrum_js::{ConsoleEntry, LogLevel};
use ferrum_layout::Rect;
use ferrum_render::{FontSystem, Painter};
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const CONSOLE_FONT_SIZE: f32 = 12.0;
pub const CONSOLE_LINE_H: f32 = 17.0;
pub const ROW_PAD_TOP: f32 = 6.0;
pub const ROW_PAD_BOTTOM: f32 = 6.0;
pub const ROW_DIVIDER_H: f32 = 1.0;
pub const ACCENT_BAR_W: f32 = 3.0;
pub const TEXT_LEFT_INSET: f32 = 26.0;
pub const TEXT_RIGHT_INSET: f32 = 8.0;
pub const SCROLLBAR_W: f32 = 10.0;
pub const TOOLBAR_H: f32 = 26.0;
pub const TOOLBAR_GAP: f32 = 6.0;

const MULTI_CLICK_MS: u64 = 450;
const MULTI_CLICK_RADIUS: f32 = 5.0;

const ICON_COPY: &str = "M 9 9 L 20 9 L 20 20 L 9 20 Z M 5 15 L 4 15 L 4 4 L 15 4 L 15 5";
const ICON_COPY_ALL: &str =
    "M 8 4 L 16 4 L 16 7 L 8 7 Z M 6 7 L 18 7 L 18 20 L 6 20 Z M 9 12 L 15 12 M 9 15.5 L 15 15.5";
const ICON_ERROR_X: &str = "M 8.5 8.5 L 15.5 15.5 M 15.5 8.5 L 8.5 15.5";
const ICON_INFO_I: &str = "M 12 10.5 L 12 16.5 M 12 7.2 L 12 7.8";

/// Visual classification of a console entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Error,
    Warn,
    Info,
    Log,
}

/// Returns the visual kind and verbatim display text slice for a [`ConsoleEntry`].
///
/// Ordinary page logs (`console.log("<- ...")`, `console.info("> ...")`) share
/// [`LogLevel`] values with REPL entries, so the text is always preserved
/// verbatim in both display and clipboard output.
pub fn classify_entry(entry: &ConsoleEntry) -> (EntryKind, &str) {
    let kind = match entry.level {
        LogLevel::Error => EntryKind::Error,
        LogLevel::Warn => EntryKind::Warn,
        LogLevel::Info => EntryKind::Info,
        LogLevel::Log => EntryKind::Log,
    };
    (kind, &entry.text)
}

/// One soft-wrapped visual line mapped to exact UTF-8 byte bounds inside the
/// entry's display text (excluding `\r` / `\n`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrappedLine {
    pub byte_start: usize,
    pub byte_end: usize,
}

/// Precomputed vertical geometry for one console entry row.
#[derive(Debug, Clone, PartialEq)]
pub struct ConsoleRowLayout {
    pub y: f32,
    pub height: f32,
    pub lines: Vec<WrappedLine>,
}

/// Cached layout for all currently visible console entries.
#[derive(Debug, Clone, Default)]
pub struct ConsoleLayout {
    pub rows: Vec<ConsoleRowLayout>,
    pub total_height: f32,
    pub text_max_w: f32,
}

/// Logical caret/selection endpoint within the visible console entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ConsolePos {
    pub entry_idx: usize,
    pub byte_offset: usize,
}

/// Active text selection inside the DevTools console output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsoleSelection {
    pub anchor: ConsolePos,
    pub focus: ConsolePos,
}

impl ConsoleSelection {
    pub fn ordered(self) -> (ConsolePos, ConsolePos) {
        if self.anchor <= self.focus {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }

    pub fn is_empty(self) -> bool {
        self.anchor == self.focus
    }
}

/// Drag selection granularity active while holding the primary mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleDragMode {
    Char,
    Word { origin: (ConsolePos, ConsolePos) },
    Entry { origin_entry: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WatermarkEntry {
    level: LogLevel,
    text: String,
}

/// Computed hit-test rectangles for the Console action toolbar buttons.
#[derive(Debug, Clone, Copy, Default)]
pub struct ConsoleToolbarRects {
    pub copy_btn: Rect,
    pub copy_all_btn: Rect,
    pub clear_btn: Rect,
    pub icon_only: bool,
}

/// Per-tab DevTools Console view state (scroll, auto-scroll, selection, clear
/// watermark, multi-click tracking, and wrapped row layout cache).
#[derive(Debug, Clone)]
pub struct ConsoleViewState {
    pub scroll_y: f32,
    pub pinned_to_bottom: bool,
    pub selection: Option<ConsoleSelection>,
    pub drag_mode: Option<ConsoleDragMode>,
    caret_anchor: Option<ConsolePos>,
    last_nav_generation: u64,
    cleared_at_total: Option<u64>,
    cleared_tail: Option<WatermarkEntry>,
    visible_entries: Vec<ConsoleEntry>,
    layout: ConsoleLayout,
    last_click_at: Option<Instant>,
    last_click_pos: (f32, f32),
    click_streak: u8,
    last_edge_scroll_at: Option<Instant>,
}

impl Default for ConsoleViewState {
    fn default() -> Self {
        Self {
            scroll_y: 0.0,
            pinned_to_bottom: true,
            selection: None,
            drag_mode: None,
            caret_anchor: None,
            last_nav_generation: 0,
            cleared_at_total: None,
            cleared_tail: None,
            visible_entries: Vec::new(),
            layout: ConsoleLayout::default(),
            last_click_at: None,
            last_click_pos: (0.0, 0.0),
            click_streak: 0,
            last_edge_scroll_at: None,
        }
    }
}

/// Collection of per-tab [`ConsoleViewState`] instances owned by `BrowserApp`.
#[derive(Debug, Default)]
pub struct DevToolsConsoleStore {
    views: HashMap<u32, ConsoleViewState>,
}

impl DevToolsConsoleStore {
    pub fn get(&self, tab_id: u32) -> Option<&ConsoleViewState> {
        self.views.get(&tab_id)
    }

    pub fn get_mut(&mut self, tab_id: u32) -> Option<&mut ConsoleViewState> {
        self.views.get_mut(&tab_id)
    }

    pub fn get_or_default_mut(&mut self, tab_id: u32) -> &mut ConsoleViewState {
        self.views.entry(tab_id).or_default()
    }

    pub fn remove(&mut self, tab_id: u32) {
        self.views.remove(&tab_id);
    }

    /// Cancels any active drag selection across all tabs and returns whether
    /// any tab had an active drag.
    pub fn cancel_all_drags(&mut self) -> bool {
        let mut had_drag = false;
        for view in self.views.values_mut() {
            if view.drag_mode.is_some() {
                had_drag = true;
            }
            view.mouse_up();
        }
        had_drag
    }
}

/// Returns the interior rectangle inside the 1px console viewport border.
pub fn inner_viewport(viewport: Rect) -> Rect {
    Rect {
        x: viewport.x + 1.0,
        y: viewport.y + 1.0,
        width: (viewport.width - 2.0).max(1.0),
        height: (viewport.height - 2.0).max(1.0),
    }
}

/// Computes the text column X coordinate and available text wrap width for the
/// given console viewport rectangle.
pub fn content_metrics(viewport: Rect) -> (f32, f32, f32, f32) {
    let row_x = viewport.x + 1.0;
    let row_w = (viewport.width - SCROLLBAR_W - 1.0).max(16.0);
    let text_x = row_x + TEXT_LEFT_INSET;
    let text_max_w = (row_w - TEXT_LEFT_INSET - TEXT_RIGHT_INSET).max(16.0);
    (row_x, row_w, text_x, text_max_w)
}

/// Computes the hit-test rectangles for the 3 Console toolbar action buttons.
pub fn toolbar_buttons(
    toolbar: Rect,
    lang: Language,
    fonts: &mut FontSystem,
) -> ConsoleToolbarRects {
    if toolbar.width <= 0.0 || toolbar.height <= 0.0 {
        return ConsoleToolbarRects::default();
    }
    let s = lang.strings();
    let labels = [
        s.devtools_console_copy,
        s.devtools_console_copy_all,
        s.devtools_console_clear,
    ];
    let gap = 6.0f32;
    let mut natural = [0.0f32; 3];
    for (i, label) in labels.iter().enumerate() {
        let tw = fonts.measure_text(label, FONT_UI, 11.5, 500, false, 0.0);
        natural[i] = (tw + 32.0).ceil();
    }
    let total_natural = natural[0] + natural[1] + natural[2] + gap * 2.0;
    let icon_only = toolbar.width < 156.0;
    let widths = if icon_only {
        let w = ((toolbar.width - gap * 2.0) / 3.0).clamp(20.0, 28.0);
        [w, w, w]
    } else if total_natural <= toolbar.width {
        natural
    } else {
        let avail = (toolbar.width - gap * 2.0).max(60.0);
        let scale = avail / (natural[0] + natural[1] + natural[2]).max(1.0);
        let mut w = [
            (natural[0] * scale).floor().max(26.0),
            (natural[1] * scale).floor().max(26.0),
            (natural[2] * scale).floor().max(26.0),
        ];
        let sum = w[0] + w[1] + w[2];
        if sum > avail {
            let excess = sum - avail;
            // Trim proportionally from the widest buttons so buttons never overflow.
            for slot in &mut w {
                let share = excess * (*slot / sum.max(1.0));
                *slot = (*slot - share).max(18.0);
            }
        }
        w
    };

    let mut x = toolbar.x;
    let mut rects = [Rect::default(); 3];
    for i in 0..3 {
        let max_w = (toolbar.right() - x).max(0.0);
        let w = widths[i].min(max_w);
        rects[i] = Rect {
            x,
            y: toolbar.y,
            width: w,
            height: toolbar.height,
        };
        x += w + gap;
    }
    ConsoleToolbarRects {
        copy_btn: rects[0],
        copy_all_btn: rects[1],
        clear_btn: rects[2],
        icon_only,
    }
}

/// Soft-wraps `text` to `max_width`, preserving explicit `\n`/`\r\n` newlines,
/// breaking at spaces and URL/code punctuation when possible, and hard-breaking
/// unspaced tokens strictly on Unicode grapheme cluster boundaries.
pub fn wrap_console_text(
    fonts: &mut FontSystem,
    text: &str,
    max_width: f32,
) -> Vec<WrappedLine> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut phys_start = 0usize;
    loop {
        let nl = text[phys_start..].find('\n').map(|rel| phys_start + rel);
        let raw_end = nl.unwrap_or(text.len());
        let phys_end = if raw_end > phys_start && bytes[raw_end - 1] == b'\r' {
            raw_end - 1
        } else {
            raw_end
        };
        wrap_physical_line(fonts, text, phys_start, phys_end, max_width, &mut out);
        match nl {
            Some(pos) => phys_start = pos + 1,
            None => break,
        }
    }
    if out.is_empty() {
        out.push(WrappedLine {
            byte_start: 0,
            byte_end: 0,
        });
    }
    out
}

fn is_break_after_punctuation(cluster: &str) -> bool {
    cluster.len() == 1
        && matches!(
            cluster.as_bytes()[0],
            b'/' | b'\\' | b'?' | b'&' | b'=' | b',' | b';' | b':' | b'-' | b'_' | b'.' | b')'
                | b']'
                | b'}'
        )
}

fn wrap_physical_line(
    fonts: &mut FontSystem,
    full_text: &str,
    phys_start: usize,
    phys_end: usize,
    max_width: f32,
    out: &mut Vec<WrappedLine>,
) {
    let line = &full_text[phys_start..phys_end];
    if line.is_empty() {
        out.push(WrappedLine {
            byte_start: phys_start,
            byte_end: phys_start,
        });
        return;
    }

    let max_w = max_width.max(1.0);
    let stops = fonts.char_x_positions(line, FONT_MONO, CONSOLE_FONT_SIZE, 400, false, 0.0);
    let monotonic = stops.windows(2).all(|w| w[1] >= w[0]);
    if monotonic && stops.last().copied().unwrap_or(0.0) <= max_w {
        out.push(WrappedLine {
            byte_start: phys_start,
            byte_end: phys_end,
        });
        return;
    }

    let mut char_byte_to_idx = Vec::with_capacity(line.len() + 1);
    let mut ci = 0usize;
    for (offset, _) in line.char_indices() {
        while char_byte_to_idx.len() <= offset {
            char_byte_to_idx.push(ci);
        }
        ci += 1;
    }
    while char_byte_to_idx.len() <= line.len() {
        char_byte_to_idx.push(ci);
    }

    let bounds: Vec<usize> = ferrum_render::text::grapheme_boundaries(line).collect();
    let mut start = 0usize;
    let mut origin = 0.0f32;
    let mut ws_break: Option<(usize, f32)> = None;
    let mut punct_break: Option<(usize, f32)> = None;

    for pair in bounds.windows(2) {
        let offset = pair[0];
        let next_off = pair[1];
        let start_ci = char_byte_to_idx[offset];
        let end_ci = char_byte_to_idx[next_off];
        let (seg_w, cur_end) = if monotonic {
            let Some(&end) = stops.get(end_ci) else {
                break;
            };
            (end - origin, end)
        } else {
            let w = fonts.measure_text(
                &line[start..next_off],
                FONT_MONO,
                CONSOLE_FONT_SIZE,
                400,
                false,
                0.0,
            );
            (w, w)
        };

        if seg_w > max_w && offset > start {
            let candidate_fits = |at: usize, pen: f32, fonts: &mut FontSystem| -> bool {
                if at <= start {
                    return false;
                }
                if monotonic {
                    cur_end - pen <= max_w
                } else {
                    fonts.measure_text(
                        &line[at..next_off],
                        FONT_MONO,
                        CONSOLE_FONT_SIZE,
                        400,
                        false,
                        0.0,
                    ) <= max_w
                }
            };

            let (next, x) = if let Some((at, pen)) = ws_break
                && candidate_fits(at, pen, fonts)
            {
                (at, pen)
            } else if let Some((at, pen)) = punct_break
                && candidate_fits(at, pen, fonts)
            {
                (at, pen)
            } else {
                (offset, if monotonic { stops[start_ci] } else { 0.0 })
            };

            out.push(WrappedLine {
                byte_start: phys_start + start,
                byte_end: phys_start + next,
            });
            start = next;
            origin = x;
            if ws_break.is_some_and(|(at, _)| at <= start) {
                ws_break = None;
            }
            if punct_break.is_some_and(|(at, _)| at <= start) {
                punct_break = None;
            }
        }

        let cluster = &line[offset..next_off];
        if cluster.chars().all(char::is_whitespace) {
            ws_break = Some((next_off, cur_end));
        } else if is_break_after_punctuation(cluster) {
            punct_break = Some((next_off, cur_end));
        }
    }

    out.push(WrappedLine {
        byte_start: phys_start + start,
        byte_end: phys_start + line.len(),
    });
}

fn row_height_for_lines(line_count: usize) -> f32 {
    ROW_PAD_TOP + (line_count.max(1) as f32) * CONSOLE_LINE_H + ROW_PAD_BOTTOM + ROW_DIVIDER_H
}

/// Computes the complete wrapped row layout for `entries` at `text_max_w`.
pub fn layout_entries(
    fonts: &mut FontSystem,
    entries: &[ConsoleEntry],
    text_max_w: f32,
) -> ConsoleLayout {
    let mut rows = Vec::with_capacity(entries.len());
    let mut y = 0.0f32;
    for entry in entries {
        let (_, text) = classify_entry(entry);
        let lines = wrap_console_text(fonts, text, text_max_w);
        let height = row_height_for_lines(lines.len());
        rows.push(ConsoleRowLayout { y, height, lines });
        y += height;
    }
    ConsoleLayout {
        rows,
        total_height: y,
        text_max_w,
    }
}

fn clamp_char_boundary(text: &str, byte_offset: usize) -> usize {
    let clamped = byte_offset.min(text.len());
    text.floor_char_boundary(clamped)
}

/// Hit-tests window coordinates `(x, y)` against the wrapped, scrolled console
/// entries, returning `(entry_idx, byte_offset)` on a valid UTF-8 grapheme
/// cluster boundary.
pub fn hit_test(
    layout: &ConsoleLayout,
    entries: &[ConsoleEntry],
    viewport: Rect,
    scroll_y: f32,
    x: f32,
    y: f32,
    fonts: &mut FontSystem,
) -> Option<ConsolePos> {
    let entry_count = layout.rows.len().min(entries.len());
    if entry_count == 0 {
        return None;
    }
    let (_, _, text_x, _) = content_metrics(viewport);
    let inner = inner_viewport(viewport);
    let cy = (y - inner.y) + scroll_y;
    if cy < 0.0 {
        return Some(ConsolePos {
            entry_idx: 0,
            byte_offset: 0,
        });
    }
    if cy >= layout.total_height {
        let last_idx = entry_count - 1;
        let last_entry = entries.get(last_idx)?;
        let (_, last_text) = classify_entry(last_entry);
        return Some(ConsolePos {
            entry_idx: last_idx,
            byte_offset: last_text.len(),
        });
    }

    let row_idx = layout.rows[..entry_count]
        .partition_point(|row| row.y + row.height <= cy)
        .min(entry_count - 1);
    let row = layout.rows.get(row_idx)?;
    let entry = entries.get(row_idx)?;
    let (_, display_text) = classify_entry(entry);
    if row.lines.is_empty() {
        return Some(ConsolePos {
            entry_idx: row_idx,
            byte_offset: 0,
        });
    }

    let rel_y = cy - (row.y + ROW_PAD_TOP);
    let line_idx = if rel_y <= 0.0 {
        0
    } else {
        ((rel_y / CONSOLE_LINE_H).floor() as usize).min(row.lines.len() - 1)
    };
    let wl = row.lines[line_idx];
    let line_start = clamp_char_boundary(display_text, wl.byte_start);
    let line_end = clamp_char_boundary(display_text, wl.byte_end).max(line_start);
    let line_text = &display_text[line_start..line_end];

    let rel_x = x - text_x;
    if rel_x <= 0.0 || line_text.is_empty() {
        return Some(ConsolePos {
            entry_idx: row_idx,
            byte_offset: line_start,
        });
    }

    let positions = fonts.char_x_positions(line_text, FONT_MONO, CONSOLE_FONT_SIZE, 400, false, 0.0);
    let mut best_byte = 0usize;
    let mut best_dist = f32::INFINITY;
    for (char_idx, byte_off) in ferrum_render::text::caret_stops(line_text) {
        let Some(&px) = positions.get(char_idx) else {
            break;
        };
        let dist = (px - rel_x).abs();
        if dist < best_dist {
            best_dist = dist;
            best_byte = byte_off;
        }
    }

    Some(ConsolePos {
        entry_idx: row_idx,
        byte_offset: line_start + best_byte,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WordClass {
    Word,
    Space,
    Newline,
    Punct,
}

fn classify_cluster(cluster: &str) -> WordClass {
    if cluster.contains('\n') || cluster.contains('\r') {
        WordClass::Newline
    } else if cluster.chars().any(|c| c.is_alphanumeric() || c == '_') {
        WordClass::Word
    } else if cluster.chars().all(char::is_whitespace) {
        WordClass::Space
    } else {
        WordClass::Punct
    }
}

/// Computes the UTF-8 grapheme-boundary word range around `byte_offset` inside
/// a single entry's display text (used for double-click word selection).
pub fn word_range_at(text: &str, byte_offset: usize) -> (usize, usize) {
    if text.is_empty() {
        return (0, 0);
    }
    let target = clamp_char_boundary(text, byte_offset);
    let bounds: Vec<usize> = ferrum_render::text::grapheme_boundaries(text).collect();
    if bounds.len() < 2 {
        return (0, text.len());
    }
    let cluster_count = bounds.len() - 1;
    let class_of = |idx: usize| classify_cluster(&text[bounds[idx]..bounds[idx + 1]]);

    let mut idx = bounds
        .partition_point(|&b| b <= target)
        .saturating_sub(1)
        .min(cluster_count - 1);

    // Clicking at the right boundary of a word (or end of line/text) should
    // select the word immediately to the left rather than whitespace/newline.
    if target == text.len() {
        idx = cluster_count - 1;
    } else if idx > 0
        && bounds[idx] == target
        && class_of(idx) != WordClass::Word
        && class_of(idx - 1) == WordClass::Word
    {
        idx -= 1;
    }

    let target_class = class_of(idx);
    if target_class == WordClass::Newline {
        return (bounds[idx], bounds[idx]);
    }

    let mut start_idx = idx;
    while start_idx > 0 && class_of(start_idx - 1) == target_class {
        start_idx -= 1;
    }
    let mut end_idx = idx + 1;
    while end_idx < cluster_count && class_of(end_idx) == target_class {
        end_idx += 1;
    }
    (bounds[start_idx], bounds[end_idx])
}

/// Extracts the plain text covered by `selection`, automatically unwrapping
/// soft-wrapped lines back to the original text, preserving explicit `\n`
/// within entries, and joining separate entries with `\n`.
pub fn selected_text(entries: &[ConsoleEntry], selection: ConsoleSelection) -> Option<String> {
    if selection.is_empty() || entries.is_empty() {
        return None;
    }
    let (start, end) = selection.ordered();
    let max_idx = entries.len() - 1;
    let s_idx = start.entry_idx.min(max_idx);
    let e_idx = end.entry_idx.min(max_idx);
    if s_idx > e_idx {
        return None;
    }

    let mut out = String::new();
    for (i, entry) in entries.iter().enumerate().take(e_idx + 1).skip(s_idx) {
        if i > s_idx {
            out.push('\n');
        }
        let (_, text) = classify_entry(entry);
        let lo = if i == s_idx {
            clamp_char_boundary(text, start.byte_offset)
        } else {
            0
        };
        let hi = if i == e_idx {
            clamp_char_boundary(text, end.byte_offset)
        } else {
            text.len()
        };
        if lo < hi {
            out.push_str(&text[lo..hi]);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Joins all visible console entries with `\n` for "Copy all".
pub fn all_text(entries: &[ConsoleEntry]) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    let mut out = String::new();
    for (i, entry) in entries.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let (_, text) = classify_entry(entry);
        out.push_str(text);
    }
    Some(out)
}

fn watermark_matches(w: &WatermarkEntry, e: &ConsoleEntry) -> bool {
    w.level == e.level && w.text == e.text
}

fn resolve_visible_start(
    cleared_at_total: &mut Option<u64>,
    cleared_tail: &mut Option<WatermarkEntry>,
    raw_entries: &[ConsoleEntry],
    console_total: u64,
) -> usize {
    let Some(cut) = *cleared_at_total else {
        return 0;
    };
    let total = console_total.max(raw_entries.len() as u64);
    // Transient empty snapshot (e.g. DevTools panel switch before worker reply):
    // keep the clear boundary intact so cleared entries never flash back.
    if raw_entries.is_empty() && total == 0 {
        return 0;
    }
    if total > cut {
        let new_count = (total - cut).min(raw_entries.len() as u64) as usize;
        if new_count >= raw_entries.len() {
            *cleared_at_total = None;
            *cleared_tail = None;
            return 0;
        }
        return raw_entries.len() - new_count;
    }
    if total == cut {
        // Detect page-initiated `console.clear()` followed by the same number
        // of different entries.
        if let (Some(tail), Some(last)) = (cleared_tail.as_ref(), raw_entries.last())
            && !watermark_matches(tail, last)
        {
            *cleared_at_total = None;
            *cleared_tail = None;
            return 0;
        }
        return raw_entries.len();
    }
    // `total < cut` (and non-zero): the page cleared its console and logged
    // fresh entries, so drop the stale clear boundary.
    *cleared_at_total = None;
    *cleared_tail = None;
    0
}

fn entries_equal(a: &[ConsoleEntry], b: &[ConsoleEntry]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|(x, y)| x.level == y.level && x.text == y.text)
}

impl ConsoleViewState {
    pub fn visible_entries(&self) -> &[ConsoleEntry] {
        &self.visible_entries
    }

    pub fn layout(&self) -> &ConsoleLayout {
        &self.layout
    }

    pub fn has_entries(&self) -> bool {
        !self.visible_entries.is_empty()
    }

    pub fn has_selection(&self) -> bool {
        self.selection.is_some_and(|s| !s.is_empty())
    }

    pub fn selected_text(&self) -> Option<String> {
        let sel = self.selection?;
        selected_text(&self.visible_entries, sel)
    }

    pub fn all_text(&self) -> Option<String> {
        all_text(&self.visible_entries)
    }

    pub fn max_scroll(&self, viewport_h: f32) -> f32 {
        let inner_h = (viewport_h - 2.0).max(1.0);
        (self.layout.total_height - inner_h).max(0.0)
    }

    pub fn scrollbar_thumb(&self, track: Rect, viewport_h: f32) -> Option<Rect> {
        if track.width <= 0.0 || track.height < 4.0 {
            return None;
        }
        let inner_h = (viewport_h - 2.0).max(1.0);
        if self.layout.total_height <= inner_h + 1.0 {
            return None;
        }
        let ratio = (inner_h / self.layout.total_height).clamp(0.0, 1.0);
        let min_h = 24.0f32.min(track.height);
        let thumb_h = (track.height * ratio).clamp(min_h, track.height);
        let max_s = self.max_scroll(viewport_h).max(1.0);
        let frac = (self.scroll_y / max_s).clamp(0.0, 1.0);
        let thumb_y = track.y + frac * (track.height - thumb_h);
        Some(Rect {
            x: track.x + 1.0,
            y: thumb_y,
            width: (track.width - 2.0).max(4.0),
            height: thumb_h,
        })
    }

    /// Re-wraps and clamps scroll for viewport resize without changing entries
    /// (used when a remote worker still holds a non-Console inspector snapshot).
    pub fn sync_viewport_only(&mut self, viewport: Rect, fonts: &mut FontSystem) {
        let (_, _, _, text_max_w) = content_metrics(viewport);
        if (self.layout.text_max_w - text_max_w).abs() >= 0.5 {
            self.layout = layout_entries(fonts, &self.visible_entries, text_max_w);
        }
        self.clamp_selection();
        let max_s = self.max_scroll(viewport.height);
        if self.pinned_to_bottom {
            self.scroll_y = max_s;
        } else {
            self.scroll_y = self.scroll_y.clamp(0.0, max_s);
            if max_s <= 0.5 {
                self.pinned_to_bottom = true;
            }
        }
    }

    /// Synchronizes cached visible entries, wrapped row layout, scroll clamping,
    /// and pinned-to-bottom auto-scrolling with the tab's latest console entries.
    pub fn sync(
        &mut self,
        nav_generation: u64,
        raw_entries: &[ConsoleEntry],
        console_total: u64,
        viewport: Rect,
        fonts: &mut FontSystem,
    ) {
        if nav_generation != self.last_nav_generation {
            self.last_nav_generation = nav_generation;
            self.cleared_at_total = None;
            self.cleared_tail = None;
            self.visible_entries.clear();
            self.layout = ConsoleLayout::default();
            self.selection = None;
            self.drag_mode = None;
            self.caret_anchor = None;
            self.last_edge_scroll_at = None;
            self.scroll_y = 0.0;
            self.pinned_to_bottom = true;
        }

        let visible_start = resolve_visible_start(
            &mut self.cleared_at_total,
            &mut self.cleared_tail,
            raw_entries,
            console_total,
        );
        let visible = &raw_entries[visible_start..];
        let (_, _, _, text_max_w) = content_metrics(viewport);

        let width_changed = (self.layout.text_max_w - text_max_w).abs() >= 0.5;
        let same_entries = entries_equal(&self.visible_entries, visible);
        let is_pure_append = !same_entries
            && visible.len() > self.visible_entries.len()
            && entries_equal(&self.visible_entries, &visible[..self.visible_entries.len()]);

        if same_entries && !width_changed {
            // Only viewport height could have changed: clamp or stay pinned.
            let max_s = self.max_scroll(viewport.height);
            if self.pinned_to_bottom {
                self.scroll_y = max_s;
            } else {
                self.scroll_y = self.scroll_y.clamp(0.0, max_s);
            }
            return;
        }

        if is_pure_append && !width_changed {
            let old_len = self.visible_entries.len();
            self.visible_entries.extend_from_slice(&visible[old_len..]);
            let mut y = self.layout.total_height;
            for entry in &self.visible_entries[old_len..] {
                let (_, text) = classify_entry(entry);
                let lines = wrap_console_text(fonts, text, text_max_w);
                let height = row_height_for_lines(lines.len());
                self.layout.rows.push(ConsoleRowLayout { y, height, lines });
                y += height;
            }
            self.layout.total_height = y;
        } else {
            if !same_entries && !is_pure_append {
                // Entries changed structurally (clear, rotation, reset): drop stale selection.
                self.selection = None;
                self.drag_mode = None;
                self.caret_anchor = None;
            }
            self.visible_entries.clear();
            self.visible_entries.extend_from_slice(visible);
            self.layout = layout_entries(fonts, &self.visible_entries, text_max_w);
        }

        self.clamp_selection();

        let max_s = self.max_scroll(viewport.height);
        if self.pinned_to_bottom {
            self.scroll_y = max_s;
        } else {
            self.scroll_y = self.scroll_y.clamp(0.0, max_s);
            if max_s <= 0.5 {
                self.pinned_to_bottom = true;
            }
        }
    }

    fn clamp_pos(&self, mut pos: ConsolePos) -> Option<ConsolePos> {
        if self.visible_entries.is_empty() {
            return None;
        }
        let max_idx = self.visible_entries.len() - 1;
        pos.entry_idx = pos.entry_idx.min(max_idx);
        let entry = self.visible_entries.get(pos.entry_idx)?;
        let (_, text) = classify_entry(entry);
        pos.byte_offset = clamp_char_boundary(text, pos.byte_offset);
        Some(pos)
    }

    fn clamp_selection(&mut self) {
        self.caret_anchor = self.caret_anchor.and_then(|p| self.clamp_pos(p));
        let Some(sel) = self.selection else {
            return;
        };
        let (Some(anchor), Some(focus)) = (self.clamp_pos(sel.anchor), self.clamp_pos(sel.focus))
        else {
            self.selection = None;
            return;
        };
        self.selection = Some(ConsoleSelection { anchor, focus });
    }

    /// Clears the visible console entries without mutating the page JS heap.
    pub fn clear(&mut self, raw_entries: &[ConsoleEntry], console_total: u64) {
        self.cleared_at_total = Some(console_total.max(raw_entries.len() as u64));
        self.cleared_tail = raw_entries.last().map(|e| WatermarkEntry {
            level: e.level,
            text: e.text.clone(),
        });
        self.visible_entries.clear();
        self.layout = ConsoleLayout {
            rows: Vec::new(),
            total_height: 0.0,
            text_max_w: self.layout.text_max_w,
        };
        self.selection = None;
        self.drag_mode = None;
        self.caret_anchor = None;
        self.last_edge_scroll_at = None;
        self.scroll_y = 0.0;
        self.pinned_to_bottom = true;
    }

    /// Selects all text across every visible console entry.
    pub fn select_all(&mut self) -> bool {
        let Some(last) = self.visible_entries.last() else {
            self.selection = None;
            self.caret_anchor = None;
            return false;
        };
        let (_, last_text) = classify_entry(last);
        let anchor = ConsolePos {
            entry_idx: 0,
            byte_offset: 0,
        };
        self.caret_anchor = Some(anchor);
        self.selection = Some(ConsoleSelection {
            anchor,
            focus: ConsolePos {
                entry_idx: self.visible_entries.len() - 1,
                byte_offset: last_text.len(),
            },
        });
        true
    }

    pub fn clear_selection(&mut self) -> bool {
        self.drag_mode = None;
        self.caret_anchor = None;
        self.last_edge_scroll_at = None;
        self.selection.take().is_some_and(|s| !s.is_empty())
    }

    pub fn scroll_by(&mut self, delta_y: f32, viewport_h: f32) -> bool {
        let max_s = self.max_scroll(viewport_h);
        let prev = self.scroll_y;
        self.scroll_y = (self.scroll_y + delta_y).clamp(0.0, max_s);
        self.pinned_to_bottom = max_s <= 0.5 || self.scroll_y >= max_s - 1.0;
        (self.scroll_y - prev).abs() > 0.01
    }

    pub fn set_scroll_fraction(&mut self, frac: f32, viewport_h: f32) {
        let max_s = self.max_scroll(viewport_h);
        self.scroll_y = (frac.clamp(0.0, 1.0) * max_s).clamp(0.0, max_s);
        self.pinned_to_bottom = max_s <= 0.5 || self.scroll_y >= max_s - 1.0;
    }

    pub fn scroll_to_top(&mut self, viewport_h: f32) {
        let max_s = self.max_scroll(viewport_h);
        self.scroll_y = 0.0;
        self.pinned_to_bottom = max_s <= 0.5;
    }

    pub fn scroll_to_bottom(&mut self, viewport_h: f32) {
        self.scroll_y = self.max_scroll(viewport_h);
        self.pinned_to_bottom = true;
    }

    /// Handles a left mouse press inside the console log viewport, detecting
    /// single-click (caret / Shift-extend), double-click (word), and
    /// triple-click (entire entry).
    pub fn mouse_down(
        &mut self,
        viewport: Rect,
        x: f32,
        y: f32,
        shift: bool,
        fonts: &mut FontSystem,
    ) {
        self.mouse_down_at(viewport, x, y, shift, Instant::now(), fonts);
    }

    pub fn mouse_down_at(
        &mut self,
        viewport: Rect,
        x: f32,
        y: f32,
        shift: bool,
        now: Instant,
        fonts: &mut FontSystem,
    ) {
        let Some(pos) = hit_test(
            &self.layout,
            &self.visible_entries,
            viewport,
            self.scroll_y,
            x,
            y,
            fonts,
        ) else {
            self.selection = None;
            self.drag_mode = None;
            return;
        };

        let inner = inner_viewport(viewport);
        let cy = (y - inner.y) + self.scroll_y;
        let on_row = cy >= 0.0 && cy < self.layout.total_height;

        let consecutive = on_row
            && self.last_click_at.is_some_and(|prev| {
                now.saturating_duration_since(prev) <= Duration::from_millis(MULTI_CLICK_MS)
            })
            && (x - self.last_click_pos.0).hypot(y - self.last_click_pos.1) <= MULTI_CLICK_RADIUS;
        self.click_streak = if consecutive {
            (self.click_streak % 3) + 1
        } else {
            1
        };
        self.last_click_at = Some(now);
        self.last_click_pos = (x, y);

        match self.click_streak {
            2 => {
                let Some(entry) = self.visible_entries.get(pos.entry_idx) else {
                    return;
                };
                let (_, text) = classify_entry(entry);
                let (ws, we) = word_range_at(text, pos.byte_offset);
                let start = ConsolePos {
                    entry_idx: pos.entry_idx,
                    byte_offset: ws,
                };
                let end = ConsolePos {
                    entry_idx: pos.entry_idx,
                    byte_offset: we,
                };
                self.caret_anchor = Some(start);
                self.selection = Some(ConsoleSelection {
                    anchor: start,
                    focus: end,
                });
                self.drag_mode = Some(ConsoleDragMode::Word {
                    origin: (start, end),
                });
            }
            3 => {
                let Some(entry) = self.visible_entries.get(pos.entry_idx) else {
                    return;
                };
                let (_, text) = classify_entry(entry);
                let start = ConsolePos {
                    entry_idx: pos.entry_idx,
                    byte_offset: 0,
                };
                self.caret_anchor = Some(start);
                self.selection = Some(ConsoleSelection {
                    anchor: start,
                    focus: ConsolePos {
                        entry_idx: pos.entry_idx,
                        byte_offset: text.len(),
                    },
                });
                self.drag_mode = Some(ConsoleDragMode::Entry {
                    origin_entry: pos.entry_idx,
                });
            }
            _ => {
                if shift
                    && let Some(anchor) = self.selection.map(|s| s.anchor).or(self.caret_anchor)
                {
                    self.caret_anchor = Some(anchor);
                    self.selection = Some(ConsoleSelection { anchor, focus: pos });
                } else {
                    self.caret_anchor = Some(pos);
                    self.selection = Some(ConsoleSelection {
                        anchor: pos,
                        focus: pos,
                    });
                }
                self.drag_mode = Some(ConsoleDragMode::Char);
            }
        }
    }

    /// Returns true while an active selection drag is held past the top or
    /// bottom viewport edge and there is still offscreen content to scroll.
    pub fn needs_edge_autoscroll(&self, viewport: Rect, mouse_y: f32) -> bool {
        if self.drag_mode.is_none() || viewport.height < 4.0 {
            return false;
        }
        let max_s = self.max_scroll(viewport.height);
        (mouse_y < viewport.y && self.scroll_y > 0.01)
            || (mouse_y > viewport.bottom() && self.scroll_y < max_s - 0.01)
    }

    /// Advances edge auto-scrolling and selection focus on application ticks
    /// while the user holds a drag stationary beyond the viewport edge.
    pub fn tick_edge_autoscroll(
        &mut self,
        viewport: Rect,
        x: f32,
        y: f32,
        now: Instant,
        fonts: &mut FontSystem,
    ) -> bool {
        let Some(mode) = self.drag_mode else {
            self.last_edge_scroll_at = None;
            return false;
        };
        if !self.needs_edge_autoscroll(viewport, y) {
            self.last_edge_scroll_at = None;
            return false;
        }
        let dt = match self.last_edge_scroll_at {
            Some(prev) => {
                let elapsed = now.saturating_duration_since(prev);
                if elapsed < Duration::from_millis(16) {
                    return false;
                }
                elapsed.as_secs_f32().min(0.05)
            }
            None => 1.0 / 60.0,
        };
        self.last_edge_scroll_at = Some(now);
        let delta = if y < viewport.y {
            let overshoot = (viewport.y - y).clamp(4.0, 48.0);
            -(overshoot * 18.0 * dt)
        } else {
            let overshoot = (y - viewport.bottom()).clamp(4.0, 48.0);
            overshoot * 18.0 * dt
        };
        let scrolled = self.scroll_by(delta, viewport.height);
        let updated = self.update_drag_selection(mode, viewport, x, y, fonts);
        scrolled || updated
    }

    /// Updates an active mouse drag selection (including edge auto-scroll when
    /// dragging above/below the console viewport).
    pub fn mouse_drag(
        &mut self,
        viewport: Rect,
        x: f32,
        y: f32,
        fonts: &mut FontSystem,
    ) -> bool {
        let Some(mode) = self.drag_mode else {
            return false;
        };

        // Smooth edge auto-scroll while drag-selecting past viewport edges.
        if y < viewport.y {
            let delta = -((viewport.y - y).min(28.0) * 0.55);
            self.scroll_by(delta, viewport.height);
            self.last_edge_scroll_at = Some(Instant::now());
        } else if y > viewport.bottom() {
            let delta = (y - viewport.bottom()).min(28.0) * 0.55;
            self.scroll_by(delta, viewport.height);
            self.last_edge_scroll_at = Some(Instant::now());
        } else {
            self.last_edge_scroll_at = None;
        }

        self.update_drag_selection(mode, viewport, x, y, fonts)
    }

    fn update_drag_selection(
        &mut self,
        mode: ConsoleDragMode,
        viewport: Rect,
        x: f32,
        y: f32,
        fonts: &mut FontSystem,
    ) -> bool {
        let Some(pos) = hit_test(
            &self.layout,
            &self.visible_entries,
            viewport,
            self.scroll_y,
            x,
            y,
            fonts,
        ) else {
            return false;
        };

        match mode {
            ConsoleDragMode::Char => {
                let anchor = self
                    .selection
                    .map(|s| s.anchor)
                    .or(self.caret_anchor)
                    .unwrap_or(pos);
                self.caret_anchor = Some(anchor);
                self.selection = Some(ConsoleSelection { anchor, focus: pos });
            }
            ConsoleDragMode::Word {
                origin: (orig_s, orig_e),
            } => {
                let Some(entry) = self.visible_entries.get(pos.entry_idx) else {
                    return false;
                };
                let (_, text) = classify_entry(entry);
                let (ws, we) = word_range_at(text, pos.byte_offset);
                let cur_s = ConsolePos {
                    entry_idx: pos.entry_idx,
                    byte_offset: ws,
                };
                let cur_e = ConsolePos {
                    entry_idx: pos.entry_idx,
                    byte_offset: we,
                };
                let (anchor, focus) = if cur_s < orig_s {
                    (orig_e, cur_s)
                } else {
                    (orig_s, cur_e)
                };
                self.caret_anchor = Some(anchor);
                self.selection = Some(ConsoleSelection { anchor, focus });
            }
            ConsoleDragMode::Entry { origin_entry } => {
                let lo = origin_entry.min(pos.entry_idx);
                let hi = origin_entry.max(pos.entry_idx);
                let Some(hi_entry) = self.visible_entries.get(hi) else {
                    return false;
                };
                let (_, hi_text) = classify_entry(hi_entry);
                let anchor = ConsolePos {
                    entry_idx: lo,
                    byte_offset: 0,
                };
                self.caret_anchor = Some(anchor);
                self.selection = Some(ConsoleSelection {
                    anchor,
                    focus: ConsolePos {
                        entry_idx: hi,
                        byte_offset: hi_text.len(),
                    },
                });
            }
        }
        true
    }

    pub fn mouse_up(&mut self) {
        self.drag_mode = None;
        self.last_edge_scroll_at = None;
        if self.selection.is_some_and(ConsoleSelection::is_empty) {
            self.selection = None;
        }
    }
}

struct RowPalette {
    bg: [u8; 4],
    accent: Option<[u8; 4]>,
    icon_color: [u8; 4],
    text_color: [u8; 4],
    divider: [u8; 4],
}

fn row_palette(kind: EntryKind, row_idx: usize, dark: bool, pal: &UiPalette) -> RowPalette {
    if dark {
        match kind {
            EntryKind::Error => RowPalette {
                bg: [54, 24, 31, 255],
                accent: Some([239, 68, 88, 255]),
                icon_color: [255, 114, 126, 255],
                text_color: [255, 176, 184, 255],
                divider: [92, 42, 52, 255],
            },
            EntryKind::Warn => RowPalette {
                bg: [50, 40, 22, 255],
                accent: Some([245, 166, 35, 255]),
                icon_color: [255, 192, 78, 255],
                text_color: [255, 218, 140, 255],
                divider: [84, 66, 34, 255],
            },
            EntryKind::Info => RowPalette {
                bg: [22, 33, 49, 255],
                accent: Some([82, 156, 244, 255]),
                icon_color: [110, 182, 255, 255],
                text_color: [210, 232, 255, 255],
                divider: [42, 60, 86, 255],
            },
            EntryKind::Log => RowPalette {
                bg: if row_idx % 2 == 0 {
                    [24, 26, 31, 255]
                } else {
                    [30, 33, 39, 255]
                },
                accent: None,
                icon_color: pal.muted,
                text_color: pal.text,
                divider: pal.row_line,
            },
        }
    } else {
        match kind {
            EntryKind::Error => RowPalette {
                bg: [254, 238, 240, 255],
                accent: Some([210, 40, 52, 255]),
                icon_color: [196, 34, 42, 255],
                text_color: [158, 20, 32, 255],
                divider: [242, 200, 205, 255],
            },
            EntryKind::Warn => RowPalette {
                bg: [254, 246, 228, 255],
                accent: Some([205, 120, 10, 255]),
                icon_color: [180, 95, 10, 255],
                text_color: [128, 68, 4, 255],
                divider: [240, 218, 174, 255],
            },
            EntryKind::Info => RowPalette {
                bg: [236, 245, 255, 255],
                accent: Some([36, 118, 214, 255]),
                icon_color: [26, 108, 204, 255],
                text_color: [20, 66, 124, 255],
                divider: [204, 222, 244, 255],
            },
            EntryKind::Log => RowPalette {
                bg: if row_idx % 2 == 0 {
                    [255, 255, 255, 255]
                } else {
                    [246, 247, 250, 255]
                },
                accent: None,
                icon_color: pal.muted,
                text_color: pal.text,
                divider: pal.row_line,
            },
        }
    }
}

fn selection_highlight_color(dark: bool) -> [u8; 4] {
    if dark {
        [30, 78, 162, 255]
    } else {
        [168, 208, 255, 255]
    }
}

fn with_alpha(c: [u8; 4], a: f32) -> [u8; 4] {
    let k = a.clamp(0.0, 1.0) * (c[3] as f32 / 255.0);
    [c[0], c[1], c[2], (k * 255.0).round() as u8]
}

fn draw_entry_icon(
    painter: &mut Painter,
    kind: EntryKind,
    row_x: f32,
    line_y: f32,
    color: [u8; 4],
    dark: bool,
) {
    let cx = row_x + ACCENT_BAR_W + 11.0;
    let cy = line_y + CONSOLE_LINE_H * 0.5;
    match kind {
        EntryKind::Error => {
            let d = 13.0;
            let badge_bg = if dark {
                [150, 32, 46, 255]
            } else {
                [210, 40, 52, 255]
            };
            painter.fill_rounded_rect(cx - d * 0.5, cy - d * 0.5, d, d, [d * 0.5; 4], badge_bg);
            painter.stroke_svg_icon(
                ICON_ERROR_X,
                cx - 6.0,
                cy - 6.0,
                12.0,
                24.0,
                1.7,
                [255, 245, 246, 255],
            );
        }
        EntryKind::Warn => {
            painter.stroke_svg_icon(
                icon_path("warning"),
                cx - 6.5,
                cy - 6.5,
                13.0,
                24.0,
                1.7,
                color,
            );
        }
        EntryKind::Info => {
            let d = 13.0;
            let badge_bg = if dark {
                [30, 74, 134, 255]
            } else {
                [36, 118, 214, 255]
            };
            painter.fill_rounded_rect(cx - d * 0.5, cy - d * 0.5, d, d, [d * 0.5; 4], badge_bg);
            painter.stroke_svg_icon(
                ICON_INFO_I,
                cx - 6.0,
                cy - 6.0,
                12.0,
                24.0,
                1.7,
                [240, 248, 255, 255],
            );
        }
        EntryKind::Log => {
            let dot = 3.5;
            painter.fill_rounded_rect(
                cx - dot * 0.5,
                cy - dot * 0.5,
                dot,
                dot,
                [dot * 0.5; 4],
                with_alpha(color, 0.45),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_toolbar_button(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    rect: Rect,
    svg_d: &str,
    label: &str,
    enabled: bool,
    accented: bool,
    icon_only: bool,
    mx: f32,
    my: f32,
    pal: &UiPalette,
    motion_id: u64,
) {
    if rect.width < 12.0 || rect.height < 12.0 {
        return;
    }
    let hovered = enabled && rect.contains(mx, my);
    let hp = motion::hover_progress(motion_id, hovered);
    let bg = if accented {
        pal.selection_bg
    } else {
        pal.omnibox_bg
    };
    painter.fill_rounded_rect(rect.x, rect.y, rect.width, rect.height, [6.0; 4], bg);
    if hp > 0.01 {
        painter.fill_rounded_rect(
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            [6.0; 4],
            with_alpha(pal.btn_hover, hp),
        );
    }
    let border_col = if accented {
        pal.active_line
    } else if hovered {
        pal.muted
    } else {
        pal.row_line
    };
    painter.stroke_rounded_border(
        rect.x,
        rect.y,
        rect.width,
        rect.height,
        [6.0; 4],
        [1.0; 4],
        [border_col; 4],
    );

    let mut fg = if accented {
        pal.link
    } else if enabled {
        pal.text
    } else {
        pal.muted
    };
    if !enabled {
        fg[3] = 115;
    }

    let icon_s = 13.0;
    let icon_y = rect.y + (rect.height - icon_s) * 0.5;
    if icon_only || rect.width < 42.0 {
        let icon_x = rect.x + (rect.width - icon_s) * 0.5;
        painter.stroke_svg_icon(svg_d, icon_x, icon_y, icon_s, 24.0, 1.7, fg);
        return;
    }

    let icon_x = rect.x + 8.0;
    painter.stroke_svg_icon(svg_d, icon_x, icon_y, icon_s, 24.0, 1.7, fg);
    let text_x = icon_x + icon_s + 5.0;
    let text_w = (rect.right() - text_x - 6.0).max(4.0);
    let shown = address::elide(label, false, |candidate| {
        fonts.measure_text(candidate, FONT_UI, 11.5, 500, false, 0.0) <= text_w
    });
    let (asc, desc) = fonts.font_vertical_metrics(FONT_UI, 11.5, 500, false);
    let base_y = (rect.y + (rect.height + asc + desc) * 0.5).round();
    painter.push_clip(text_x, rect.y, text_w, rect.height);
    painter.draw_text(
        fonts,
        text_x,
        base_y,
        &shown,
        FONT_UI,
        11.5,
        500,
        false,
        0.0,
        fg,
    );
    painter.pop_clip();
}

/// Paints the DevTools Console toolbar, wrapped log entries with visual row
/// separation, text selection highlights, and vertical scrollbar.
#[allow(clippy::too_many_arguments)]
pub fn paint(
    painter: &mut Painter,
    fonts: &mut FontSystem,
    toolbar_rect: Rect,
    viewport: Rect,
    scrollbar_track: Rect,
    toolbar_out: &mut ConsoleToolbarRects,
    scrollbar_thumb_out: &mut Rect,
    view: Option<&ConsoleViewState>,
    fallback_entries: &[ConsoleEntry],
    mouse_pos: (f32, f32),
    dark: bool,
    pal: &UiPalette,
    lang: Language,
    console_focused: bool,
) {
    let s = lang.strings();
    let (mx, my) = mouse_pos;

    let mut fallback_view;
    let view = match view {
        Some(v) => v,
        None => {
            fallback_view = ConsoleViewState::default();
            fallback_view.sync(
                0,
                fallback_entries,
                fallback_entries.len() as u64,
                viewport,
                fonts,
            );
            &fallback_view
        }
    };

    // 1. Compact Console Action Toolbar (Copy / Copy all / Clear + optional counters)
    let btns = toolbar_buttons(toolbar_rect, lang, fonts);
    *toolbar_out = btns;
    let has_sel = view.has_selection();
    let has_entries = view.has_entries();

    draw_toolbar_button(
        painter,
        fonts,
        btns.copy_btn,
        ICON_COPY,
        s.devtools_console_copy,
        has_sel,
        has_sel,
        btns.icon_only,
        mx,
        my,
        pal,
        610,
    );
    draw_toolbar_button(
        painter,
        fonts,
        btns.copy_all_btn,
        ICON_COPY_ALL,
        s.devtools_console_copy_all,
        has_entries,
        false,
        btns.icon_only,
        mx,
        my,
        pal,
        611,
    );
    draw_toolbar_button(
        painter,
        fonts,
        btns.clear_btn,
        icon_path("clear"),
        s.devtools_console_clear,
        has_entries,
        false,
        btns.icon_only,
        mx,
        my,
        pal,
        612,
    );

    // Compact right-aligned error / warning counters if horizontal space permits.
    let mut err_count = 0usize;
    let mut warn_count = 0usize;
    for entry in view.visible_entries() {
        match entry.level {
            LogLevel::Error => err_count += 1,
            LogLevel::Warn => warn_count += 1,
            _ => {}
        }
    }
    let counters_left = btns.clear_btn.right() + 8.0;
    if (err_count > 0 || warn_count > 0) && toolbar_rect.right() - counters_left >= 28.0 {
        let mut rx = toolbar_rect.right();
        let (asc, desc) = fonts.font_vertical_metrics(FONT_MONO, 11.0, 600, false);
        let base_y = (toolbar_rect.y + (toolbar_rect.height + asc + desc) * 0.5).round();
        for (count, col, sym) in [
            (warn_count, pal.warning, "▲"),
            (err_count, pal.danger, "×"),
        ] {
            if count == 0 {
                continue;
            }
            let badge = format!("{sym}{count}");
            let bw = fonts.measure_text(&badge, FONT_MONO, 11.0, 600, false, 0.0) + 10.0;
            if rx - bw < counters_left {
                break;
            }
            rx -= bw;
            painter.fill_rounded_rect(
                rx,
                toolbar_rect.y + 3.0,
                bw,
                toolbar_rect.height - 6.0,
                [5.0; 4],
                with_alpha(col, if dark { 0.16 } else { 0.14 }),
            );
            painter.draw_text(
                fonts,
                rx + 5.0,
                base_y,
                &badge,
                FONT_MONO,
                11.0,
                600,
                false,
                0.0,
                col,
            );
            rx -= 4.0;
        }
    }

    // 2. Sunken Console Viewport Surface + Border
    *scrollbar_thumb_out = Rect::default();
    if viewport.width < 4.0 || viewport.height < 4.0 {
        return;
    }
    let surface_bg = if dark {
        [18, 20, 25, 255]
    } else {
        [248, 249, 251, 255]
    };
    painter.fill_rounded_rect(
        viewport.x,
        viewport.y,
        viewport.width,
        viewport.height,
        [6.0; 4],
        surface_bg,
    );
    let border_col = if console_focused {
        with_alpha(pal.active_line, 0.65)
    } else {
        pal.row_line
    };
    painter.stroke_rounded_border(
        viewport.x,
        viewport.y,
        viewport.width,
        viewport.height,
        [6.0; 4],
        [1.0; 4],
        [border_col; 4],
    );

    // 3. Entries List (clipped cleanly inside the rounded viewport border)
    let (row_x, row_w, text_x, _) = content_metrics(viewport);
    let inner_y = viewport.y + 1.0;
    let inner_h = (viewport.height - 2.0).max(1.0);
    painter.push_rounded_clip(row_x, inner_y, row_w, inner_h, [5.0, 0.0, 0.0, 5.0]);

    let entries = view.visible_entries();
    let layout = view.layout();
    if entries.is_empty() {
        let (asc, desc) = fonts.font_vertical_metrics(FONT_UI, 12.0, 400, false);
        let base_y = (inner_y + 16.0 + (CONSOLE_LINE_H + asc + desc) * 0.5).round();
        painter.draw_text(
            fonts,
            row_x + 12.0,
            base_y,
            s.devtools_console_empty,
            FONT_UI,
            12.0,
            400,
            false,
            0.0,
            pal.muted,
        );
    } else {
        let scroll_y = view.scroll_y;
        let vis_top = scroll_y;
        let vis_bottom = scroll_y + inner_h;
        let first_idx = layout
            .rows
            .partition_point(|r| r.y + r.height <= vis_top)
            .min(layout.rows.len());
        let sel_ordered = view.selection.filter(|sel| !sel.is_empty()).map(ConsoleSelection::ordered);
        let sel_bg = selection_highlight_color(dark);
        let (mono_asc, mono_desc) =
            fonts.font_vertical_metrics(FONT_MONO, CONSOLE_FONT_SIZE, 400, false);

        for row_idx in first_idx..layout.rows.len() {
            let row = &layout.rows[row_idx];
            if row.y > vis_bottom {
                break;
            }
            let Some(entry) = entries.get(row_idx) else {
                break;
            };
            let (kind, display_text) = classify_entry(entry);
            let rp = row_palette(kind, row_idx, dark, pal);
            let screen_y = inner_y + (row.y - scroll_y);
            let body_h = (row.height - ROW_DIVIDER_H).max(1.0);

            // Row background fill
            painter.fill_rect(row_x, screen_y, row_w, body_h, rp.bg);

            // Left accent bar for Error / Warn / Info / REPL input
            if let Some(accent) = rp.accent {
                painter.fill_rect(row_x, screen_y, ACCENT_BAR_W, body_h, accent);
            }

            // Gutter icon aligned with the first visual line of the entry
            draw_entry_icon(
                painter,
                kind,
                row_x,
                screen_y + ROW_PAD_TOP,
                rp.icon_color,
                dark,
            );

            // Optional selection highlight within this row
            let row_sel = sel_ordered.and_then(|(s_pos, e_pos)| {
                if row_idx < s_pos.entry_idx || row_idx > e_pos.entry_idx {
                    return None;
                }
                let lo = if row_idx == s_pos.entry_idx {
                    clamp_char_boundary(display_text, s_pos.byte_offset)
                } else {
                    0
                };
                let hi = if row_idx == e_pos.entry_idx {
                    clamp_char_boundary(display_text, e_pos.byte_offset)
                } else {
                    display_text.len()
                };
                Some((lo, hi, row_idx < e_pos.entry_idx))
            });

            // Paint wrapped lines (highlights first, then crisp glyphs)
            for (li, wl) in row.lines.iter().enumerate() {
                let line_y = screen_y + ROW_PAD_TOP + (li as f32) * CONSOLE_LINE_H;
                if line_y + CONSOLE_LINE_H < inner_y || line_y > inner_y + inner_h {
                    continue;
                }
                let ls = clamp_char_boundary(display_text, wl.byte_start);
                let le = clamp_char_boundary(display_text, wl.byte_end).max(ls);
                let line_text = &display_text[ls..le];

                if let Some((sel_lo, sel_hi, continues_next_entry)) = row_sel {
                    let ov_s = ls.max(sel_lo);
                    let ov_e = le.min(sel_hi);
                    if ov_s < ov_e {
                        let c0 = line_text[..ov_s - ls].chars().count();
                        let c1 = line_text[..ov_e - ls].chars().count();
                        for (x0, x1) in fonts.selection_spans(
                            line_text,
                            c0..c1,
                            FONT_MONO,
                            CONSOLE_FONT_SIZE,
                            400,
                            false,
                            0.0,
                        ) {
                            painter.fill_rounded_rect(
                                text_x + x0,
                                line_y,
                                (x1 - x0).max(2.0),
                                CONSOLE_LINE_H,
                                [2.0; 4],
                                sel_bg,
                            );
                        }
                    } else if line_text.is_empty()
                        && (sel_lo <= ls && (le < sel_hi || continues_next_entry))
                    {
                        painter.fill_rounded_rect(
                            text_x,
                            line_y,
                            6.0,
                            CONSOLE_LINE_H,
                            [2.0; 4],
                            sel_bg,
                        );
                    }
                }

                if !line_text.is_empty() {
                    let baseline = (line_y + (CONSOLE_LINE_H + mono_asc + mono_desc) * 0.5).round();
                    painter.draw_text(
                        fonts,
                        text_x,
                        baseline,
                        line_text,
                        FONT_MONO,
                        CONSOLE_FONT_SIZE,
                        400,
                        false,
                        0.0,
                        rp.text_color,
                    );
                }
            }

            // Crisp 1px bottom divider separating every console entry
            painter.fill_rect(
                row_x,
                screen_y + body_h,
                row_w,
                ROW_DIVIDER_H,
                rp.divider,
            );
        }
    }
    painter.pop_clip();

    // 4. Vertical Scrollbar Track & Thumb
    *scrollbar_thumb_out = Rect::default();
    if scrollbar_track.width > 0.0 && scrollbar_track.height > 0.0 {
        painter.fill_rect(
            scrollbar_track.x,
            scrollbar_track.y,
            1.0,
            scrollbar_track.height,
            with_alpha(pal.row_line, 0.7),
        );
        if let Some(thumb) = view.scrollbar_thumb(scrollbar_track, viewport.height) {
            *scrollbar_thumb_out = thumb;
            let hov = thumb.contains(mx, my);
            painter.fill_rounded_rect(
                thumb.x + 1.0,
                thumb.y,
                (thumb.width - 2.0).max(4.0),
                thumb.height,
                [3.0; 4],
                if hov { pal.muted } else { pal.border },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(level: LogLevel, text: &str) -> ConsoleEntry {
        ConsoleEntry {
            level,
            text: text.to_owned(),
        }
    }

    fn rgb_at(p: &Painter, x: f32, y: f32) -> [u8; 3] {
        let px = p.pixels[(y as u32 as usize) * p.width as usize + x as u32 as usize];
        [
            ((px >> 16) & 255) as u8,
            ((px >> 8) & 255) as u8,
            (px & 255) as u8,
        ]
    }

    #[test]
    fn wrapping_handles_spaces_urls_unspaced_tokens_newlines_and_utf8() {
        let mut fonts = FontSystem::new();

        // 1. Short single line stays on 1 visual line.
        let short = "Hello Ferrum";
        let lines = wrap_console_text(&mut fonts, short, 220.0);
        assert_eq!(lines.len(), 1);
        assert_eq!(&short[lines[0].byte_start..lines[0].byte_end], short);

        // 2. Long line with spaces wraps cleanly without exceeding max width.
        let spaced = "Module error: AbortError: Script interrupted while loading web platform test suite";
        let lines = wrap_console_text(&mut fonts, spaced, 120.0);
        assert!(lines.len() >= 4, "expected multiple wrapped lines, got {}", lines.len());
        let mut rebuilt = String::new();
        for wl in &lines {
            let slice = &spaced[wl.byte_start..wl.byte_end];
            assert!(
                fonts.measure_text(slice, FONT_MONO, CONSOLE_FONT_SIZE, 400, false, 0.0) <= 121.0,
                "overflowed line: {slice:?}"
            );
            rebuilt.push_str(slice);
        }
        assert_eq!(rebuilt, spaced, "soft wrap must preserve exact bytes");

        // 3. Long URL breaks cleanly at punctuation and never overflows.
        let url = "https://wpt.fyi/results/css/css-grid/subgrid/very_long_segment_without_spaces_1234567890?label=master&aligned=true";
        let lines = wrap_console_text(&mut fonts, url, 110.0);
        assert!(lines.len() >= 4);
        assert_eq!(
            lines
                .iter()
                .map(|wl| &url[wl.byte_start..wl.byte_end])
                .collect::<String>(),
            url
        );
        for wl in &lines {
            let slice = &url[wl.byte_start..wl.byte_end];
            assert!(
                fonts.measure_text(slice, FONT_MONO, CONSOLE_FONT_SIZE, 400, false, 0.0) <= 111.0,
                "URL line overflowed: {slice:?}"
            );
        }

        // 4. Explicit `\n` and `\r\n` stack trace with blank line preserved verbatim.
        let stack = "TypeError: x is not a function\r\n    at foo (app.js:12:5)\n\n    at bar (main.js:99:1)";
        let lines = wrap_console_text(&mut fonts, stack, 300.0);
        assert_eq!(lines.len(), 4);
        assert_eq!(&stack[lines[0].byte_start..lines[0].byte_end], "TypeError: x is not a function");
        assert_eq!(&stack[lines[1].byte_start..lines[1].byte_end], "    at foo (app.js:12:5)");
        assert_eq!(&stack[lines[2].byte_start..lines[2].byte_end], "");
        assert_eq!(&stack[lines[3].byte_start..lines[3].byte_end], "    at bar (main.js:99:1)");

        // 5. Cyrillic, emoji, and combining characters never slice mid-UTF-8 or mid-grapheme.
        let unicode = "Ошибка консоли: проверка переноса длинного_идентификатора_кириллицей😀👍🏾е\u{308}конец";
        let lines = wrap_console_text(&mut fonts, unicode, 92.0);
        assert!(lines.len() >= 4);
        let mut concat = String::new();
        for wl in &lines {
            assert!(unicode.is_char_boundary(wl.byte_start));
            assert!(unicode.is_char_boundary(wl.byte_end));
            concat.push_str(&unicode[wl.byte_start..wl.byte_end]);
        }
        assert_eq!(concat, unicode);
        // Combining sequence "е\u{308}" must stay together on one line.
        assert!(lines
            .iter()
            .any(|wl| unicode[wl.byte_start..wl.byte_end].contains("е\u{308}")));
    }

    #[test]
    fn hit_test_maps_coordinates_across_wrapped_lines_and_scroll() {
        let mut fonts = FontSystem::new();
        let entries = vec![
            entry(LogLevel::Error, "Первая строка с очень длинным текстом для переноса на несколько визуальных строк"),
            entry(LogLevel::Log, "alpha beta gamma"),
            entry(LogLevel::Warn, "line one\nline two"),
        ];
        let viewport = Rect {
            x: 100.0,
            y: 80.0,
            width: 240.0,
            height: 90.0,
        };
        let (_, _, text_x, text_max_w) = content_metrics(viewport);
        let layout = layout_entries(&mut fonts, &entries, text_max_w);
        assert!(layout.rows[0].lines.len() >= 2, "first entry should wrap");
        assert_eq!(layout.rows[2].lines.len(), 2, "third entry has explicit newline");

        // Hit second wrapped line of entry 0.
        let inner = inner_viewport(viewport);
        let line1_y = inner.y + layout.rows[0].y + ROW_PAD_TOP + CONSOLE_LINE_H + 4.0;
        let pos = hit_test(&layout, &entries, viewport, 0.0, text_x + 2.0, line1_y, &mut fonts)
            .expect("hit line 1");
        assert_eq!(pos.entry_idx, 0);
        assert_eq!(pos.byte_offset, layout.rows[0].lines[1].byte_start);
        assert!(entries[0].text.is_char_boundary(pos.byte_offset));

        // Scroll down and hit middle of entry 1 ("alpha beta gamma").
        let scroll_y = layout.rows[0].height;
        let row1_screen_y = inner.y + (layout.rows[1].y - scroll_y) + ROW_PAD_TOP + 5.0;
        let beta_x = text_x
            + fonts.measure_text("alpha ", FONT_MONO, CONSOLE_FONT_SIZE, 400, false, 0.0)
            + 2.0;
        let pos1 = hit_test(&layout, &entries, viewport, scroll_y, beta_x, row1_screen_y, &mut fonts)
            .expect("hit scrolled row 1");
        assert_eq!(pos1.entry_idx, 1);
        assert!((5..=7).contains(&pos1.byte_offset), "got {}", pos1.byte_offset);

        // Hit second line of entry 2 after scrolling.
        let row2_line1_y = inner.y + (layout.rows[2].y - scroll_y) + ROW_PAD_TOP + CONSOLE_LINE_H + 4.0;
        let pos2 = hit_test(&layout, &entries, viewport, scroll_y, text_x + 1.0, row2_line1_y, &mut fonts)
            .expect("hit row 2 line 1");
        assert_eq!(pos2.entry_idx, 2);
        assert_eq!(pos2.byte_offset, "line one\n".len());

        // Above viewport clamps to (0, 0); below content clamps to end of last entry.
        assert_eq!(
            hit_test(&layout, &entries, viewport, 0.0, text_x, viewport.y - 20.0, &mut fonts),
            Some(ConsolePos {
                entry_idx: 0,
                byte_offset: 0
            })
        );
        assert_eq!(
            hit_test(&layout, &entries, viewport, 0.0, text_x, viewport.y + 5000.0, &mut fonts),
            Some(ConsolePos {
                entry_idx: 2,
                byte_offset: entries[2].text.len()
            })
        );
    }

    #[test]
    fn selection_extraction_handles_wrapped_partial_reversed_and_multi_entry() {
        let entries = vec![
            entry(LogLevel::Error, "AbortError: Script interrupted by timeout"),
            entry(LogLevel::Info, "> 21 * 2"),
            entry(LogLevel::Log, "<- 42"),
            entry(LogLevel::Warn, "строка 1\nстрока 2"),
        ];

        // Partial selection within a single entry (unwraps soft-wrap automatically).
        let sel = ConsoleSelection {
            anchor: ConsolePos {
                entry_idx: 0,
                byte_offset: 12,
            },
            focus: ConsolePos {
                entry_idx: 0,
                byte_offset: 30,
            },
        };
        assert_eq!(
            selected_text(&entries, sel).as_deref(),
            Some("Script interrupted")
        );

        // Reversed drag (right-to-left) produces identical text.
        let rev = ConsoleSelection {
            anchor: sel.focus,
            focus: sel.anchor,
        };
        assert_eq!(
            selected_text(&entries, rev).as_deref(),
            Some("Script interrupted")
        );

        // Multi-entry selection (bottom-to-top reversed) joins entries with `\n`
        // and preserves prefixes and inner `\n` verbatim.
        let multi = ConsoleSelection {
            anchor: ConsolePos {
                entry_idx: 3,
                byte_offset: "строка 1\nстрока".len(),
            },
            focus: ConsolePos {
                entry_idx: 1,
                byte_offset: 0,
            },
        };
        assert_eq!(
            selected_text(&entries, multi).as_deref(),
            Some("> 21 * 2\n<- 42\nстрока 1\nстрока")
        );

        // Empty selection yields None.
        let empty = ConsoleSelection {
            anchor: ConsolePos {
                entry_idx: 0,
                byte_offset: 5,
            },
            focus: ConsolePos {
                entry_idx: 0,
                byte_offset: 5,
            },
        };
        assert_eq!(selected_text(&entries, empty), None);

        // Copy all joins every visible entry with `\n` verbatim.
        assert_eq!(
            all_text(&entries).as_deref(),
            Some("AbortError: Script interrupted by timeout\n> 21 * 2\n<- 42\nстрока 1\nстрока 2")
        );
    }

    #[test]
    fn double_click_and_triple_click_select_word_and_entry() {
        let mut fonts = FontSystem::new();
        let entries = vec![
            entry(LogLevel::Error, "AbortError: Ошибка_скрипта 42"),
            entry(LogLevel::Log, "second entry"),
        ];
        let viewport = Rect {
            x: 20.0,
            y: 40.0,
            width: 340.0,
            height: 200.0,
        };
        let mut view = ConsoleViewState::default();
        view.sync(1, &entries, entries.len() as u64, viewport, &mut fonts);

        let (_, _, text_x, _) = content_metrics(viewport);
        let click_x = text_x
            + fonts.measure_text("AbortError: Ошиб", FONT_MONO, CONSOLE_FONT_SIZE, 400, false, 0.0);
        let click_y = viewport.y + ROW_PAD_TOP + 6.0;
        let t0 = Instant::now();

        // Single click places collapsed caret.
        view.mouse_down_at(viewport, click_x, click_y, false, t0, &mut fonts);
        view.mouse_up();
        assert_eq!(view.selected_text(), None);

        // Double click selects Cyrillic identifier word "Ошибка_скрипта".
        view.mouse_down_at(
            viewport,
            click_x,
            click_y,
            false,
            t0 + Duration::from_millis(120),
            &mut fonts,
        );
        view.mouse_up();
        assert_eq!(view.selected_text().as_deref(), Some("Ошибка_скрипта"));

        // Triple click selects the entire console entry.
        view.mouse_down_at(
            viewport,
            click_x,
            click_y,
            false,
            t0 + Duration::from_millis(240),
            &mut fonts,
        );
        view.mouse_up();
        assert_eq!(
            view.selected_text().as_deref(),
            Some("AbortError: Ошибка_скрипта 42")
        );
    }

    #[test]
    fn resize_rewraps_clamps_scroll_and_preserves_auto_scroll_pinning() {
        let mut fonts = FontSystem::new();
        let mut entries: Vec<ConsoleEntry> = (0..12)
            .map(|i| {
                entry(
                    LogLevel::Log,
                    &format!("Entry #{i}: some moderately long log output text for wrapping tests"),
                )
            })
            .collect();

        let wide = Rect {
            x: 0.0,
            y: 0.0,
            width: 380.0,
            height: 120.0,
        };
        let narrow = Rect {
            x: 0.0,
            y: 0.0,
            width: 180.0,
            height: 120.0,
        };
        let mut view = ConsoleViewState::default();
        view.sync(1, &entries, entries.len() as u64, wide, &mut fonts);
        assert!(view.pinned_to_bottom);
        let wide_total = view.layout().total_height;
        assert!((view.scroll_y - view.max_scroll(wide.height)).abs() < 0.5);

        // Narrowing increases wrapped total height and stays pinned to bottom.
        view.sync(1, &entries, entries.len() as u64, narrow, &mut fonts);
        assert!(view.layout().total_height > wide_total);
        assert!((view.scroll_y - view.max_scroll(narrow.height)).abs() < 0.5);

        // User scrolls up to read older entries: unpins auto-scroll.
        view.scroll_by(-120.0, narrow.height);
        assert!(!view.pinned_to_bottom);
        let saved_scroll = view.scroll_y;

        // New log arrives while scrolled up: scroll position stays put!
        entries.push(entry(LogLevel::Error, "Brand new error"));
        view.sync(1, &entries, entries.len() as u64, narrow, &mut fonts);
        assert!(!view.pinned_to_bottom);
        assert!((view.scroll_y - saved_scroll).abs() < 0.5);

        // Widening back clamps scroll_y within the new smaller max_scroll.
        view.sync(1, &entries, entries.len() as u64, wide, &mut fonts);
        assert!(view.scroll_y <= view.max_scroll(wide.height) + 0.01);

        // Scrolling back to bottom re-pins auto-scroll.
        view.scroll_to_bottom(wide.height);
        assert!(view.pinned_to_bottom);
        entries.push(entry(LogLevel::Info, "Auto-scrolled entry"));
        view.sync(1, &entries, entries.len() as u64, wide, &mut fonts);
        assert!((view.scroll_y - view.max_scroll(wide.height)).abs() < 0.5);
    }

    #[test]
    fn clear_watermark_hides_old_entries_reveals_new_and_handles_rotation() {
        let mut fonts = FontSystem::new();
        let vp = Rect {
            x: 0.0,
            y: 0.0,
            width: 300.0,
            height: 200.0,
        };
        let mut view = ConsoleViewState::default();
        let mut raw = vec![
            entry(LogLevel::Log, "A"),
            entry(LogLevel::Warn, "B"),
            entry(LogLevel::Error, "C"),
        ];
        view.sync(1, &raw, 3, vp, &mut fonts);
        assert_eq!(view.visible_entries().len(), 3);

        // Clear hides existing entries.
        view.clear(&raw, 3);
        view.sync(1, &raw, 3, vp, &mut fonts);
        assert!(view.visible_entries().is_empty());

        // Appending a new entry reveals only the new entry.
        raw.push(entry(LogLevel::Info, "D"));
        view.sync(1, &raw, 4, vp, &mut fonts);
        assert_eq!(view.visible_entries().len(), 1);
        assert_eq!(view.visible_entries()[0].text, "D");

        // Sliding window drops "A" and "B" from the front and appends "E" (total advances to 5).
        raw.remove(0);
        raw.remove(0);
        raw.push(entry(LogLevel::Log, "E"));
        view.sync(1, &raw, 5, vp, &mut fonts);
        assert_eq!(view.visible_entries().len(), 2);
        assert_eq!(view.visible_entries()[0].text, "D");
        assert_eq!(view.visible_entries()[1].text, "E");

        // Navigation resets the clear boundary and shows fresh page logs.
        let next_page = vec![entry(LogLevel::Log, "Fresh page")];
        view.sync(2, &next_page, 1, vp, &mut fonts);
        assert_eq!(view.visible_entries().len(), 1);
        assert_eq!(view.visible_entries()[0].text, "Fresh page");
    }

    #[test]
    fn paint_draws_distinct_row_tints_dividers_accent_bars_and_selection() {
        motion::reset_for_test();
        let mut fonts = FontSystem::new();
        let entries = vec![
            entry(LogLevel::Error, "Boom error"),
            entry(LogLevel::Warn, "Heads up warning"),
            entry(LogLevel::Log, "Plain log line"),
        ];
        let toolbar = Rect {
            x: 10.0,
            y: 10.0,
            width: 360.0,
            height: TOOLBAR_H,
        };
        let viewport = Rect {
            x: 10.0,
            y: 42.0,
            width: 360.0,
            height: 220.0,
        };
        let sb_track = Rect {
            x: viewport.right() - SCROLLBAR_W,
            y: viewport.y + 1.0,
            width: SCROLLBAR_W - 1.0,
            height: viewport.height - 2.0,
        };

        let mut view = ConsoleViewState::default();
        view.sync(1, &entries, entries.len() as u64, viewport, &mut fonts);
        view.select_all();

        for dark in [true, false] {
            let pal = UiPalette::for_theme(dark);
            let mut painter = Painter::new(400, 300);
            painter.clear(pal.panel_bg);
            let mut tb_rects = ConsoleToolbarRects::default();
            let mut sb_thumb = Rect::default();
            paint(
                &mut painter,
                &mut fonts,
                toolbar,
                viewport,
                sb_track,
                &mut tb_rects,
                &mut sb_thumb,
                Some(&view),
                &entries,
                (0.0, 0.0),
                dark,
                &pal,
                Language::Ru,
                true,
            );

            // Toolbar buttons are laid out cleanly within toolbar bounds.
            assert!(tb_rects.copy_btn.width > 20.0);
            assert!(tb_rects.copy_all_btn.x > tb_rects.copy_btn.right());
            assert!(tb_rects.clear_btn.right() <= toolbar.right() + 0.5);

            // Row 0 (Error) has a distinct red left accent bar and tinted background vs Row 1 (Warn).
            let r0 = &view.layout().rows[0];
            let r1 = &view.layout().rows[1];
            let err_accent_px = rgb_at(&painter, viewport.x + 2.0, viewport.y + 1.0 + r0.y + 10.0);
            let warn_accent_px = rgb_at(&painter, viewport.x + 2.0, viewport.y + 1.0 + r1.y + 10.0);
            assert_ne!(err_accent_px, warn_accent_px, "Error and Warn accent bars must differ");

            let err_bg_px = rgb_at(&painter, viewport.x + 300.0, viewport.y + 1.0 + r0.y + 3.0);
            let warn_bg_px = rgb_at(&painter, viewport.x + 300.0, viewport.y + 1.0 + r1.y + 3.0);
            assert_ne!(err_bg_px, warn_bg_px, "Error and Warn row backgrounds must differ");

            // Divider line at bottom of Row 0 differs from Row 0 background.
            let err_div_px = rgb_at(
                &painter,
                viewport.x + 300.0,
                viewport.y + 1.0 + r0.y + r0.height - 1.0,
            );
            assert_ne!(err_div_px, err_bg_px, "1px bottom divider must separate rows");
        }
    }

    #[test]
    fn app_console_focus_selection_scroll_context_menu_and_clear_work_end_to_end() {
        use crate::app::BrowserApp;
        use crate::ui::{ActiveFocus, ContextMenuAction, DevToolsTab};
        use ferrum_platform::{Key, Modifiers, MouseButton, PlatformWindow, WindowConfig, WindowEvent};

        let mut app = BrowserApp::new_isolated(1100, 640, Some("about:blank"));
        let mut win = PlatformWindow::new_headless(WindowConfig {
            width: 1100,
            height: 640,
            ..Default::default()
        });
        app.storage.settings.language = Language::Ru;
        app.render_and_present(&mut win);

        // Open DevTools (F12) and click the Console tab button.
        app.handle_event(
            WindowEvent::KeyDown {
                key: Key::F12,
                code: String::from("F12"),
                key_code: 123,
                modifiers: Modifiers::default(),
                repeat: false,
            },
            &mut win,
        );
        app.render_and_present(&mut win);
        let console_tab = app.chrome_layout.devtools_tab_btns[1];
        app.handle_event(
            WindowEvent::MouseDown {
                button: MouseButton::Left,
                x: console_tab.x + 8.0,
                y: console_tab.y + 8.0,
                modifiers: Modifiers::default(),
            },
            &mut win,
        );
        app.handle_event(
            WindowEvent::MouseUp {
                button: MouseButton::Left,
                x: console_tab.x + 8.0,
                y: console_tab.y + 8.0,
                modifiers: Modifiers::default(),
            },
            &mut win,
        );
        assert_eq!(app.devtools_tab, DevToolsTab::Console);
        assert_eq!(app.focus, ActiveFocus::ConsoleRepl);

        // Populate console with enough wrapped entries to overflow vertically.
        {
            let js = app.cur_tab_mut().js.as_mut().expect("js runtime");
            for i in 0..16 {
                js.console.push(entry(
                    if i % 3 == 0 {
                        LogLevel::Error
                    } else if i % 3 == 1 {
                        LogLevel::Warn
                    } else {
                        LogLevel::Log
                    },
                    &format!("Сообщение #{i}: https://wpt.fyi/results/long_path_segment_{i}/test.html"),
                ));
            }
        }
        app.render_and_present(&mut win);

        let tab_id = app.cur_tab().id;
        let vp = app.chrome_layout.devtools_console_rect;
        let max_scroll = app
            .devtools_console
            .get(tab_id)
            .expect("console view")
            .max_scroll(vp.height);
        assert!(max_scroll > 0.0, "console must be scrollable");
        assert!(app.chrome_layout.devtools_console_scrollbar_thumb.height >= 24.0);

        // Mouse wheel up over console scrolls console and unpins auto-scroll.
        let page_scroll_before = app.cur_tab().scroll_y;
        app.handle_event(
            WindowEvent::MouseWheel {
                delta_x: 0.0,
                delta_y: 2.0,
                x: vp.x + 40.0,
                y: vp.y + 40.0,
                modifiers: Modifiers::default(),
            },
            &mut win,
        );
        let view = app.devtools_console.get(tab_id).unwrap();
        assert!(view.scroll_y < max_scroll);
        assert!(!view.pinned_to_bottom);
        assert_eq!(app.cur_tab().scroll_y, page_scroll_before);

        // Click inside console viewport focuses ConsoleOutput; Ctrl+A selects all console text.
        app.handle_event(
            WindowEvent::MouseDown {
                button: MouseButton::Left,
                x: vp.x + 40.0,
                y: vp.y + 20.0,
                modifiers: Modifiers::default(),
            },
            &mut win,
        );
        app.handle_event(
            WindowEvent::MouseUp {
                button: MouseButton::Left,
                x: vp.x + 40.0,
                y: vp.y + 20.0,
                modifiers: Modifiers::default(),
            },
            &mut win,
        );
        assert_eq!(app.focus, ActiveFocus::ConsoleOutput);

        app.handle_event(
            WindowEvent::KeyDown {
                key: Key::Char('a'),
                code: String::from("KeyA"),
                key_code: 65,
                modifiers: Modifiers {
                    ctrl: true,
                    ..Default::default()
                },
                repeat: false,
            },
            &mut win,
        );
        let selected = app
            .devtools_console
            .get(tab_id)
            .unwrap()
            .selected_text()
            .expect("Ctrl+A should select all console entries");
        assert!(selected.contains("Сообщение #0:"));
        assert!(selected.contains("Сообщение #15:"));

        // Right-click inside console opens console context menu (preserving selection).
        app.handle_event(
            WindowEvent::MouseDown {
                button: MouseButton::Right,
                x: vp.x + 50.0,
                y: vp.y + 50.0,
                modifiers: Modifiers::default(),
            },
            &mut win,
        );
        let menu = app.context_menu.as_ref().expect("console context menu");
        assert!(menu
            .items
            .iter()
            .any(|(lbl, act)| lbl == "Копировать" && *act == ContextMenuAction::ConsoleCopySelection));
        assert!(menu
            .items
            .iter()
            .any(|(lbl, act)| lbl == "Копировать всё" && *act == ContextMenuAction::ConsoleCopyAll));
        assert!(menu
            .items
            .iter()
            .any(|(lbl, act)| lbl == "Очистить" && *act == ContextMenuAction::ConsoleClear));
        app.context_menu = None;

        // Clicking REPL input focuses ConsoleRepl; typing and Ctrl+A edit REPL without colliding.
        let rr = app.chrome_layout.devtools_repl_rect;
        app.handle_event(
            WindowEvent::MouseDown {
                button: MouseButton::Left,
                x: rr.x + 30.0,
                y: rr.y + 12.0,
                modifiers: Modifiers::default(),
            },
            &mut win,
        );
        app.handle_event(
            WindowEvent::MouseUp {
                button: MouseButton::Left,
                x: rr.x + 30.0,
                y: rr.y + 12.0,
                modifiers: Modifiers::default(),
            },
            &mut win,
        );
        assert_eq!(app.focus, ActiveFocus::ConsoleRepl);
        for ch in "2+2".chars() {
            app.handle_event(WindowEvent::CharInput(ch), &mut win);
        }
        assert_eq!(app.repl_input.text, "2+2");
        app.handle_event(
            WindowEvent::KeyDown {
                key: Key::Char('a'),
                code: String::from("KeyA"),
                key_code: 65,
                modifiers: Modifiers {
                    ctrl: true,
                    ..Default::default()
                },
                repeat: false,
            },
            &mut win,
        );
        assert_eq!(app.repl_input.selected_text().as_deref(), Some("2+2"));

        // Clicking Clear toolbar button clears visible entries without touching JS heap.
        app.render_and_present(&mut win);
        let clear_btn = app.chrome_layout.devtools_console_clear_btn;
        app.handle_event(
            WindowEvent::MouseDown {
                button: MouseButton::Left,
                x: clear_btn.x + 8.0,
                y: clear_btn.y + 8.0,
                modifiers: Modifiers::default(),
            },
            &mut win,
        );
        app.handle_event(
            WindowEvent::MouseUp {
                button: MouseButton::Left,
                x: clear_btn.x + 8.0,
                y: clear_btn.y + 8.0,
                modifiers: Modifiers::default(),
            },
            &mut win,
        );
        assert!(!app.devtools_console.get(tab_id).unwrap().has_entries());
        assert!(app.devtools_console.get(tab_id).unwrap().selected_text().is_none());
    }

    #[test]
    fn short_window_scrollbar_thumb_never_panics() {
        use crate::app::BrowserApp;
        use crate::ui::DevToolsTab;
        use ferrum_platform::{PlatformWindow, WindowConfig};

        let mut fonts = FontSystem::new();
        let entries = vec![
            entry(LogLevel::Error, "Error 1"),
            entry(LogLevel::Warn, "Warn 2"),
            entry(LogLevel::Log, "Log 3"),
        ];
        let mut view = ConsoleViewState::default();
        let short_vp = Rect {
            x: 10.0,
            y: 10.0,
            width: 320.0,
            height: 16.0,
        };
        view.sync(1, &entries, entries.len() as u64, short_vp, &mut fonts);
        for track_h in [0.0f32, 1.0, 3.9, 4.0, 10.0, 23.5, 24.0, 80.0] {
            let track = Rect {
                x: short_vp.right() - SCROLLBAR_W,
                y: short_vp.y + 1.0,
                width: SCROLLBAR_W - 1.0,
                height: track_h,
            };
            let thumb = view.scrollbar_thumb(track, short_vp.height);
            if track_h < 4.0 {
                assert!(thumb.is_none());
            } else {
                let t = thumb.expect("thumb present for track_h >= 4");
                assert!(t.height > 0.0 && t.height <= track_h + 0.01);
                assert!(t.y >= track.y - 0.01 && t.bottom() <= track.bottom() + 0.01);
            }
        }

        // Real short BrowserApp window (225px high with bookmarks bar + DevTools Console).
        let mut app = BrowserApp::new_isolated(900, 225, Some("about:blank"));
        let mut win = PlatformWindow::new_headless(WindowConfig {
            width: 900,
            height: 225,
            ..Default::default()
        });
        app.storage.settings.show_bookmark_bar = true;
        app.show_devtools = true;
        app.devtools_tab = DevToolsTab::Console;
        app.cur_tab_mut()
            .js
            .as_mut()
            .unwrap()
            .console
            .extend(entries);
        app.render_and_present(&mut win);
        let tb = app.chrome_layout.devtools_console_scrollbar_thumb;
        let tr = app.chrome_layout.devtools_console_scrollbar_track;
        assert!(tb.height <= tr.height + 0.01);
    }

    #[test]
    fn clear_watermark_survives_transient_empty_and_handles_shorter_relog() {
        let mut fonts = FontSystem::new();
        let vp = Rect {
            x: 0.0,
            y: 0.0,
            width: 300.0,
            height: 160.0,
        };
        let mut view = ConsoleViewState::default();

        // 1. Transient empty snapshot (e.g. DevTools panel switch in worker mode) preserves clear boundary.
        let initial = vec![entry(LogLevel::Log, "A"), entry(LogLevel::Warn, "B")];
        view.sync(1, &initial, 2, vp, &mut fonts);
        view.clear(&initial, 2);
        view.sync(1, &[], 0, vp, &mut fonts);
        assert!(view.visible_entries().is_empty());
        view.sync(1, &initial, 2, vp, &mut fonts);
        assert!(
            view.visible_entries().is_empty(),
            "cleared entries must not reappear after a transient empty snapshot"
        );

        // 2. Identical entries cleared -> page calls console.clear(); console.log("ok") (shorter slice).
        let dup = vec![entry(LogLevel::Log, "ok"), entry(LogLevel::Log, "ok")];
        view.sync(2, &dup, 2, vp, &mut fonts);
        assert_eq!(view.visible_entries().len(), 2);
        view.clear(&dup, 2);
        view.sync(2, &dup, 2, vp, &mut fonts);
        assert!(view.visible_entries().is_empty());
        let relogged = vec![entry(LogLevel::Log, "ok")];
        view.sync(2, &relogged, 1, vp, &mut fonts);
        assert_eq!(
            view.visible_entries().len(),
            1,
            "shorter post-clear log must not remain hidden behind stale clear boundary"
        );
        assert_eq!(view.visible_entries()[0].text, "ok");

        // 3. sync_viewport_only re-wraps cached entries without discarding them.
        let narrow = Rect {
            x: 0.0,
            y: 0.0,
            width: 140.0,
            height: 160.0,
        };
        view.sync_viewport_only(narrow, &mut fonts);
        assert_eq!(view.visible_entries().len(), 1);
    }

    #[test]
    fn shift_click_extends_selection_from_previous_single_click() {
        let mut fonts = FontSystem::new();
        let entries = vec![
            entry(LogLevel::Log, "alpha beta gamma delta"),
            entry(LogLevel::Log, "second line here"),
        ];
        let vp = Rect {
            x: 20.0,
            y: 40.0,
            width: 340.0,
            height: 200.0,
        };
        let mut view = ConsoleViewState::default();
        view.sync(1, &entries, entries.len() as u64, vp, &mut fonts);

        let (_, _, text_x, _) = content_metrics(vp);
        let inner = inner_viewport(vp);
        let row0_y = inner.y + ROW_PAD_TOP + 6.0;
        let x_beta = text_x
            + fonts.measure_text("alpha ", FONT_MONO, CONSOLE_FONT_SIZE, 400, false, 0.0);
        let x_delta = text_x
            + fonts.measure_text("alpha beta gamma ", FONT_MONO, CONSOLE_FONT_SIZE, 400, false, 0.0);
        let x_alpha = text_x + 1.0;

        let t0 = Instant::now();
        // Single-click + release sets caret anchor with no visible selection.
        view.mouse_down_at(vp, x_beta, row0_y, false, t0, &mut fonts);
        view.mouse_up();
        assert!(!view.has_selection());

        // Shift+Click forward extends from saved caret anchor.
        view.mouse_down_at(
            vp,
            x_delta,
            row0_y,
            true,
            t0 + Duration::from_secs(1),
            &mut fonts,
        );
        view.mouse_up();
        assert_eq!(view.selected_text().as_deref(), Some("beta gamma "));

        // Shift+Click backward extends in reverse from the same anchor.
        view.mouse_down_at(
            vp,
            x_alpha,
            row0_y,
            true,
            t0 + Duration::from_secs(2),
            &mut fonts,
        );
        view.mouse_up();
        assert_eq!(view.selected_text().as_deref(), Some("alpha "));

        // clear_selection reports true once for a non-empty selection, then false.
        assert!(view.clear_selection());
        assert!(!view.clear_selection());
    }

    #[test]
    fn pinned_auto_scroll_tracks_taller_replacement_at_fixed_cap() {
        let mut fonts = FontSystem::new();
        let vp = Rect {
            x: 0.0,
            y: 0.0,
            width: 240.0,
            height: 110.0,
        };
        let mut entries: Vec<ConsoleEntry> = (0..6)
            .map(|i| entry(LogLevel::Log, &format!("short {i}")))
            .collect();
        let mut view = ConsoleViewState::default();
        view.sync(1, &entries, 6, vp, &mut fonts);
        assert!(view.pinned_to_bottom);
        let max_before = view.max_scroll(vp.height);
        assert!((view.scroll_y - max_before).abs() < 0.5);

        // Rotate at fixed cap: drop a 1-line entry, append a tall multi-line entry.
        entries.remove(0);
        entries.push(entry(
            LogLevel::Error,
            "StackError: line1\n    at frame2\n    at frame3\n    at frame4\n    at frame5",
        ));
        view.sync(1, &entries, 7, vp, &mut fonts);
        let max_after = view.max_scroll(vp.height);
        assert!(max_after > max_before + 30.0);
        assert!(view.pinned_to_bottom);
        assert!(
            (view.scroll_y - max_after).abs() < 0.5,
            "pinned scroll_y ({}) must snap to new max_scroll ({})",
            view.scroll_y,
            max_after
        );

        // Defensive: hit_test with mismatched shorter entries slice never panics.
        let pos = hit_test(
            view.layout(),
            &entries[..2],
            vp,
            0.0,
            20.0,
            vp.y + 5000.0,
            &mut fonts,
        );
        assert_eq!(
            pos,
            Some(ConsolePos {
                entry_idx: 1,
                byte_offset: entries[1].text.len(),
            })
        );
    }

    #[test]
    fn clear_boundary_tracks_identical_messages_past_320_cap() {
        let mut fonts = FontSystem::new();
        let vp = Rect {
            x: 0.0,
            y: 0.0,
            width: 320.0,
            height: 200.0,
        };
        let full_window: Vec<ConsoleEntry> = (0..320)
            .map(|_| entry(LogLevel::Log, "ping"))
            .collect();
        let mut view = ConsoleViewState::default();
        view.sync(1, &full_window, 320, vp, &mut fonts);
        assert_eq!(view.visible_entries().len(), 320);

        // Clear all 320 identical entries.
        view.clear(&full_window, 320);
        view.sync(1, &full_window, 320, vp, &mut fonts);
        assert!(view.visible_entries().is_empty());

        // One more identical "ping" arrives: snapshot is still 320 identical entries,
        // but console_total advanced to 321, so the 1 new entry must appear!
        view.sync(1, &full_window, 321, vp, &mut fonts);
        assert_eq!(view.visible_entries().len(), 1);
        assert_eq!(view.visible_entries()[0].text, "ping");

        // 50 more identical "ping" entries arrive (total = 371 -> 51 visible).
        view.sync(1, &full_window, 371, vp, &mut fonts);
        assert_eq!(view.visible_entries().len(), 51);

        // 400 more entries arrive (total = 771 -> full 320 window visible).
        view.sync(1, &full_window, 771, vp, &mut fonts);
        assert_eq!(view.visible_entries().len(), 320);
    }

    #[test]
    fn ordinary_log_and_info_messages_preserve_arrow_prefixes_verbatim() {
        let entries = vec![
            entry(LogLevel::Log, "<- response"),
            entry(LogLevel::Info, "> request"),
        ];
        assert_eq!(classify_entry(&entries[0]), (EntryKind::Log, "<- response"));
        assert_eq!(classify_entry(&entries[1]), (EntryKind::Info, "> request"));
        assert_eq!(
            all_text(&entries).as_deref(),
            Some("<- response\n> request")
        );
        let sel = ConsoleSelection {
            anchor: ConsolePos {
                entry_idx: 0,
                byte_offset: 0,
            },
            focus: ConsolePos {
                entry_idx: 1,
                byte_offset: entries[1].text.len(),
            },
        };
        assert_eq!(
            selected_text(&entries, sel).as_deref(),
            Some("<- response\n> request")
        );
    }

    #[test]
    fn stationary_pointer_edge_drag_advances_scroll_and_selection_on_tick() {
        use crate::app::BrowserApp;
        use crate::ui::DevToolsTab;
        use ferrum_platform::{Modifiers, MouseButton, PlatformWindow, WindowConfig, WindowEvent};

        let mut fonts = FontSystem::new();
        let entries: Vec<ConsoleEntry> = (0..20)
            .map(|i| entry(LogLevel::Log, &format!("Row {i:02} content")))
            .collect();
        let vp = Rect {
            x: 10.0,
            y: 40.0,
            width: 300.0,
            height: 120.0,
        };
        let mut view = ConsoleViewState::default();
        view.sync(1, &entries, entries.len() as u64, vp, &mut fonts);
        view.scroll_to_top(vp.height);
        assert_eq!(view.scroll_y, 0.0);

        let t0 = Instant::now();
        // Start drag at the start of row 0, then move pointer below viewport bottom.
        view.mouse_down_at(vp, vp.x + 20.0, vp.y + 12.0, false, t0, &mut fonts);
        view.mouse_drag(vp, vp.x + 35.0, vp.bottom() + 24.0, &mut fonts);
        let scroll_after_move = view.scroll_y;
        assert!(scroll_after_move > 0.0);
        assert!(view.needs_edge_autoscroll(vp, vp.bottom() + 24.0));

        // Hold pointer stationary and advance ticks: scroll & selection keep moving down.
        let mut cur_t = Instant::now();
        for _ in 0..8 {
            cur_t += Duration::from_millis(30);
            assert!(view.tick_edge_autoscroll(
                vp,
                vp.x + 35.0,
                vp.bottom() + 24.0,
                cur_t,
                &mut fonts
            ));
        }
        assert!(view.scroll_y > scroll_after_move + 40.0);
        let sel_text = view.selected_text().expect("selection extended while scrolling");
        assert!(sel_text.contains("Row 00"));
        assert!(sel_text.lines().count() >= 5);

        // BrowserApp integration: next_event_wait uses 60 FPS cap while stationary edge drag is active.
        let mut app = BrowserApp::new_isolated(1000, 400, Some("about:blank"));
        let mut win = PlatformWindow::new_headless(WindowConfig {
            width: 1000,
            height: 400,
            ..Default::default()
        });
        app.show_devtools = true;
        app.devtools_tab = DevToolsTab::Console;
        app.cur_tab_mut()
            .js
            .as_mut()
            .unwrap()
            .console
            .extend(entries);
        app.render_and_present(&mut win);
        let tab_id = app.cur_tab().id;
        let app_vp = app.chrome_layout.devtools_console_rect;
        app.devtools_console
            .get_or_default_mut(tab_id)
            .scroll_to_top(app_vp.height);
        app.handle_event(
            WindowEvent::MouseDown {
                button: MouseButton::Left,
                x: app_vp.x + 35.0,
                y: app_vp.y + 12.0,
                modifiers: Modifiers::default(),
            },
            &mut win,
        );
        app.handle_event(
            WindowEvent::MouseMove {
                x: app_vp.x + 35.0,
                y: app_vp.bottom() + 20.0,
                modifiers: Modifiers::default(),
            },
            &mut win,
        );
        assert!(
            app.next_event_wait() <= Duration::from_millis(20),
            "stationary edge drag must schedule smooth 60 FPS wakeup"
        );
        app.handle_event(
            WindowEvent::MouseUp {
                button: MouseButton::Left,
                x: app_vp.x + 35.0,
                y: app_vp.bottom() + 20.0,
                modifiers: Modifiers::default(),
            },
            &mut win,
        );
        assert!(!app
            .devtools_console
            .get(tab_id)
            .unwrap()
            .needs_edge_autoscroll(app_vp, app_vp.bottom() + 20.0));
    }
}
