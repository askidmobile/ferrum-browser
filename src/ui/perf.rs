//! Real-time GUI & DevTools Processing / Rendering Load Telemetry (`Нагрузка`):
//! - 60-frame stacked pipeline history ring & rolling 1-second FPS counter
//! - Persistent 22 px Live Telemetry Strip across all DevTools tabs
//! - Subtle omnibox busy / background-network pill when stalled (`>= 120 ms`) or active
//! - `DevToolsTab::Performance` (`Нагрузка`) 4-section live profiler & Long Tasks log

use super::*;
use crate::assets::{FONT_MONO, FONT_UI};
use crate::i18n::{Language, format_bytes, format_duration_ms, format_stage_us};
use crate::tab::{PerfLongTask, PerfSnapshot};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub const TELEMETRY_STRIP_H: f32 = 22.0;
pub const FRAME_HISTORY_CAP: usize = 60;
pub const BUDGET_60FPS_US: u32 = 16_667;
pub const LONG_TASK_US: u32 = 50_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PresentMode {
    #[default]
    Full,
    DirtyRows,
    VideoOnly,
}

impl PresentMode {
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Full => "Full",
            Self::DirtyRows => "DirtyRows",
            Self::VideoOnly => "VideoOnly",
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct FrameSample {
    pub js_us: u32,
    pub style_us: u32,
    pub layout_us: u32,
    pub paint_us: u32,
    pub ui_chrome_us: u32,
    pub present_us: u32,
    pub scroll_blit_hit: bool,
    pub dirty_pixels_pct: u8,
}

impl FrameSample {
    #[inline]
    pub fn total_us(&self) -> u32 {
        self.js_us
            .saturating_add(self.style_us)
            .saturating_add(self.layout_us)
            .saturating_add(self.paint_us)
            .saturating_add(self.ui_chrome_us)
            .saturating_add(self.present_us)
    }
}

#[derive(Debug)]
pub struct AppPerfState {
    pub history: VecDeque<FrameSample>,
    present_times: VecDeque<Instant>,
    pub ui_chrome_us: u32,
    pub present_us: u32,
    pub present_mode: PresentMode,
    last_tab_id: u32,
    last_tab_seq: u32,
    last_renderer_epoch: u32,
    last_cum: (u64, u64, u64, u64),
    pub long_task_scroll: usize,
}

impl Default for AppPerfState {
    fn default() -> Self {
        Self {
            history: VecDeque::with_capacity(FRAME_HISTORY_CAP),
            present_times: VecDeque::with_capacity(128),
            ui_chrome_us: 0,
            present_us: 0,
            present_mode: PresentMode::Full,
            last_tab_id: 0,
            last_tab_seq: 0,
            last_renderer_epoch: 0,
            last_cum: (0, 0, 0, 0),
            long_task_scroll: 0,
        }
    }
}

impl AppPerfState {
    pub fn on_tab_switched(&mut self) {
        self.long_task_scroll = 0;
    }

    pub fn clear(&mut self) {
        self.history.clear();
        self.present_times.clear();
        self.long_task_scroll = 0;
    }

    pub fn scroll_long_tasks(&mut self, delta_rows: isize, max_scroll: usize) -> bool {
        let next = if delta_rows < 0 {
            self.long_task_scroll
                .saturating_sub(delta_rows.unsigned_abs())
        } else {
            self.long_task_scroll.saturating_add(delta_rows as usize)
        }
        .min(max_scroll);
        if next != self.long_task_scroll {
            self.long_task_scroll = next;
            true
        } else {
            false
        }
    }

    pub fn record_frame(
        &mut self,
        now: Instant,
        tab_id: u32,
        stage_timings: (u64, u64, u64, u64, bool, u8, u32, u32),
        ui_chrome_us: u32,
        present_us: u32,
        present_mode: PresentMode,
    ) {
        #[inline]
        fn stage_delta_u32(cur: u64, prev: u64) -> u32 {
            (if cur >= prev { cur - prev } else { cur }).min(u32::MAX as u64) as u32
        }

        self.ui_chrome_us = ui_chrome_us;
        self.present_us = present_us;
        self.present_mode = present_mode;

        while self
            .present_times
            .front()
            .is_some_and(|&t| now.saturating_duration_since(t) > Duration::from_secs(1))
        {
            self.present_times.pop_front();
        }
        self.present_times.push_back(now);

        let (
            cum_js,
            cum_style,
            cum_layout,
            cum_paint,
            scroll_blit_hit,
            dirty_pixels_pct,
            seq,
            renderer_epoch,
        ) = stage_timings;
        let switched_existing_tab = self.last_tab_id != 0 && tab_id != self.last_tab_id;
        let renderer_replaced = !switched_existing_tab
            && self.last_tab_id != 0
            && renderer_epoch != self.last_renderer_epoch;
        let new_tab_turn =
            tab_id != self.last_tab_id || renderer_replaced || seq != self.last_tab_seq;
        self.last_tab_id = tab_id;
        self.last_tab_seq = seq;
        self.last_renderer_epoch = renderer_epoch;

        let sample = if switched_existing_tab {
            // Re-baseline cumulative counters when switching to another already-running
            // tab so its prior lifetime work does not spike as a single frame.
            self.last_cum = (cum_js, cum_style, cum_layout, cum_paint);
            FrameSample {
                js_us: 0,
                style_us: 0,
                layout_us: 0,
                paint_us: 0,
                ui_chrome_us,
                present_us,
                scroll_blit_hit,
                dirty_pixels_pct: 0,
            }
        } else if new_tab_turn {
            let (prev_js, prev_style, prev_layout, prev_paint) = if renderer_replaced {
                (0, 0, 0, 0)
            } else {
                self.last_cum
            };
            self.last_cum = (cum_js, cum_style, cum_layout, cum_paint);
            FrameSample {
                js_us: stage_delta_u32(cum_js, prev_js),
                style_us: stage_delta_u32(cum_style, prev_style),
                layout_us: stage_delta_u32(cum_layout, prev_layout),
                paint_us: stage_delta_u32(cum_paint, prev_paint),
                ui_chrome_us,
                present_us,
                scroll_blit_hit,
                dirty_pixels_pct,
            }
        } else {
            FrameSample {
                js_us: 0,
                style_us: 0,
                layout_us: 0,
                paint_us: 0,
                ui_chrome_us,
                present_us,
                scroll_blit_hit,
                dirty_pixels_pct: 0,
            }
        };

        if self.history.len() >= FRAME_HISTORY_CAP {
            self.history.pop_front();
        }
        self.history.push_back(sample);
    }

    pub fn fps(&self, now: Instant) -> u32 {
        self.present_times
            .iter()
            .filter(|&&t| now.saturating_duration_since(t) <= Duration::from_secs(1))
            .count() as u32
    }

    pub fn last_sample(&self) -> FrameSample {
        self.history.back().copied().unwrap_or(FrameSample {
            ui_chrome_us: self.ui_chrome_us,
            present_us: self.present_us,
            ..FrameSample::default()
        })
    }

    pub fn p95_frame_us(&self) -> u32 {
        if self.history.is_empty() {
            return 0;
        }
        let mut totals: Vec<u32> = self.history.iter().map(FrameSample::total_us).collect();
        totals.sort_unstable();
        let idx = ((totals.len() * 95).saturating_sub(1) / 100).min(totals.len() - 1);
        totals[idx]
    }

    pub fn dropped_frames(&self) -> usize {
        self.history
            .iter()
            .filter(|s| s.total_us() > BUDGET_60FPS_US)
            .count()
    }
}

#[derive(Debug, Clone, Default)]
pub struct PerfHitRects {
    pub clear_btn: Rect,
    pub long_tasks_rect: Rect,
    pub max_long_task_scroll: usize,
}

/// Computes pixel heights of the 4 stacked sparkline segments
/// (`JS`, `Style + Layout`, `Paint`, `UI / GPU`) within `inner_h`.
///
/// Every non-zero segment gets at least `1 px` while headroom remains, and the
/// total never exceeds `inner_h`. Never panics, even when an earlier dominant
/// segment consumes nearly all headroom or inputs are degenerate.
pub fn stacked_segment_heights(segment_us: [u32; 4], max_us: u32, inner_h: f32) -> [f32; 4] {
    let mut out = [0.0f32; 4];
    if !inner_h.is_finite() || inner_h <= 0.0 {
        return out;
    }
    let scale = max_us.max(1) as f32;
    let mut remaining = inner_h;
    for (slot, &us) in out.iter_mut().zip(segment_us.iter()) {
        if us == 0 {
            continue;
        }
        if remaining <= 0.2 {
            break;
        }
        let raw = (us as f32 / scale) * inner_h;
        let raw = if raw.is_finite() { raw } else { inner_h };
        let h = raw.max(1.0).min(remaining);
        *slot = h;
        remaining -= h;
    }
    out
}

pub fn stage_tag(stage: u8) -> &'static str {
    match stage {
        1 => "JS",
        2 => "TMR",
        3 => "RAF",
        4 => "EVT",
        5 => "OBS",
        6 => "GC",
        7 => "CSS",
        8 => "LAY",
        9 => "PNT",
        _ => "TASK",
    }
}

/// Computes the width reserved inside the right side of the unfocused omnibox
/// when the subtle busy/background-network status pill is visible.
pub fn toolbar_pill_text(
    tab: &Tab,
    now: Instant,
    lang: Language,
    pal: &UiPalette,
) -> Option<(String, [u8; 4])> {
    let s = lang.strings();
    let stall_ms = tab.live_stall_ms(now);
    if stall_ms >= 120 {
        let color = if stall_ms >= 1000 {
            pal.danger
        } else {
            pal.warning
        };
        let label = format!(
            "{} {}",
            s.perf_pill_busy,
            format_duration_ms(lang, u64::from(stall_ms))
        );
        return Some((label, color));
    }
    if !tab.is_loading() {
        let (_, bg_net) = tab.active_network_counts();
        if bg_net > 0 {
            return Some((s.perf_pill_net_label(usize::from(bg_net)), pal.warning));
        }
    }
    None
}

/// Paints the subtle busy / background-network pill inside the right edge of the
/// omnibox (to the left of the bookmark star). Returns the width consumed (`0.0` when idle).
pub fn paint_toolbar_pill(
    p: &mut Painter,
    fonts: &mut FontSystem,
    star_btn: Rect,
    omnibox_rect: Rect,
    tab: &Tab,
    now: Instant,
    lang: Language,
    pal: &UiPalette,
) -> f32 {
    if omnibox_rect.width < 190.0 {
        return 0.0;
    }
    let Some((label, color)) = toolbar_pill_text(tab, now, lang, pal) else {
        return 0.0;
    };
    let tw = fonts.measure_text(&label, FONT_MONO, 10.5, 600, false, 0.0);
    let pw = (tw + 14.0).ceil();
    let ph = 20.0;
    let px = star_btn.x - pw - 4.0;
    if px <= omnibox_rect.x + 80.0 {
        return 0.0;
    }
    let py = omnibox_rect.y + (omnibox_rect.height - ph) * 0.5;
    let r = Rect {
        x: px,
        y: py,
        width: pw,
        height: ph,
    };
    p.fill_rounded_rect(
        r.x,
        r.y,
        r.width,
        r.height,
        [5.0; 4],
        [color[0], color[1], color[2], 32],
    );
    p.stroke_rounded_border(
        r.x,
        r.y,
        r.width,
        r.height,
        [5.0; 4],
        [1.0; 4],
        [[color[0], color[1], color[2], 120]; 4],
    );
    let pill_base_y = text_baseline(fonts, r, 10.5);
    p.draw_text(
        fonts,
        r.x + 7.0,
        pill_base_y,
        &label,
        FONT_MONO,
        10.5,
        600,
        false,
        0.0,
        color,
    );
    pw + 6.0
}

/// Paints the persistent 22 px Live Telemetry Strip shown beneath the 4 DevTools tab buttons.
#[allow(clippy::too_many_arguments)]
pub fn paint_strip(
    p: &mut Painter,
    fonts: &mut FontSystem,
    rect: Rect,
    tab: &Tab,
    perf: &AppPerfState,
    now: Instant,
    pal: &UiPalette,
    lang: Language,
) {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return;
    }
    let s = lang.strings();
    p.fill_rounded_rect(rect.x, rect.y, rect.width, rect.height, [5.0; 4], pal.omnibox_bg);
    p.stroke_rounded_border(
        rect.x,
        rect.y,
        rect.width,
        rect.height,
        [5.0; 4],
        [1.0; 4],
        [pal.border; 4],
    );

    let stall_ms = tab.live_stall_ms(now);
    let pending_net = usize::from(tab.pending_total_net());
    let (ram_ws, ram_priv) = tab.cached_memory_bytes();
    let ram_used = ram_ws.max(ram_priv);
    let ram_str = if ram_used > 0 {
        format_bytes(lang, ram_used)
    } else {
        String::new()
    };

    let base_y = text_baseline(fonts, rect, 10.0);
    p.push_clip(rect.x + 4.0, rect.y, (rect.width - 8.0).max(4.0), rect.height);

    // Right-aligned RAM + Pending Net summary.
    let mut right_parts = Vec::with_capacity(2);
    if pending_net > 0 {
        right_parts.push(s.perf_strip_net_wait_label(pending_net));
    }
    if !ram_str.is_empty() {
        right_parts.push(ram_str);
    }
    let right_text = right_parts.join(" · ");
    let right_w = if right_text.is_empty() {
        0.0
    } else {
        fonts.measure_text(&right_text, FONT_MONO, 10.0, 500, false, 0.0)
    };
    let right_x = rect.right() - 6.0 - right_w;
    if right_w > 0.0 && right_x > rect.x + 80.0 {
        p.draw_text(
            fonts,
            right_x,
            base_y,
            &right_text,
            FONT_MONO,
            10.0,
            500,
            false,
            0.0,
            if pending_net > 0 {
                pal.warning
            } else {
                pal.muted
            },
        );
    }

    let avail_left = if right_w > 0.0 {
        (right_x - rect.x - 12.0).max(40.0)
    } else {
        (rect.width - 12.0).max(40.0)
    };

    if stall_ms >= 120 {
        let color = if stall_ms >= 1000 {
            pal.danger
        } else {
            pal.warning
        };
        let banner = s.perf_stalled_banner_label(&format_duration_ms(lang, u64::from(stall_ms)));
        let elided = address::elide(&banner, false, |t| {
            fonts.measure_text(t, FONT_MONO, 10.0, 600, false, 0.0) <= avail_left
        });
        p.draw_text(
            fonts,
            rect.x + 6.0,
            base_y,
            &elided,
            FONT_MONO,
            10.0,
            600,
            false,
            0.0,
            color,
        );
    } else {
        let fps = perf.fps(now);
        let last = perf.last_sample();
        let (js_us, style_us, layout_us, paint_us) =
            (last.js_us, last.style_us, last.layout_us, last.paint_us);
        let gpu_us = perf.ui_chrome_us.saturating_add(perf.present_us);
        let total_us = js_us
            .saturating_add(style_us)
            .saturating_add(layout_us)
            .saturating_add(paint_us)
            .saturating_add(gpu_us);
        let layout_total_ms = (style_us.saturating_add(layout_us)) as f64 / 1000.0;
        let left_full = format!(
            "{fps} FPS · {} [JS {:.1} · {} {:.1} · {} {:.1} · GPU {:.1}]",
            format_stage_us(lang, total_us),
            js_us as f64 / 1000.0,
            s.perf_strip_layout,
            layout_total_ms,
            s.perf_strip_paint,
            paint_us as f64 / 1000.0,
            gpu_us as f64 / 1000.0,
        );
        let left_short = format!("{fps} FPS · {}", format_stage_us(lang, total_us));
        let chosen = if fonts.measure_text(&left_full, FONT_MONO, 10.0, 500, false, 0.0)
            <= avail_left
        {
            left_full
        } else {
            address::elide(&left_short, false, |t| {
                fonts.measure_text(t, FONT_MONO, 10.0, 500, false, 0.0) <= avail_left
            })
        };
        let color = if total_us >= LONG_TASK_US {
            pal.danger
        } else if total_us > BUDGET_60FPS_US {
            pal.warning
        } else {
            pal.text
        };
        p.draw_text(
            fonts,
            rect.x + 6.0,
            base_y,
            &chosen,
            FONT_MONO,
            10.0,
            500,
            false,
            0.0,
            color,
        );
    }

    p.pop_clip();
}

/// Paints the 4th DevTools tab (`Нагрузка` / `DevToolsTab::Performance`).
#[allow(clippy::too_many_arguments)]
pub fn paint_panel(
    p: &mut Painter,
    fonts: &mut FontSystem,
    area: Rect,
    tab: &Tab,
    snapshot: Option<&PerfSnapshot>,
    perf: &AppPerfState,
    hits: &mut PerfHitRects,
    mouse: (f32, f32),
    now: Instant,
    pal: &UiPalette,
    lang: Language,
) {
    *hits = PerfHitRects::default();
    let s = lang.strings();
    let default_snap = PerfSnapshot::default();
    let snap = snapshot.unwrap_or(&default_snap);

    let left = area.x + 4.0;
    let right = area.right() - 4.0;
    let width = (right - left).max(40.0);
    let mut y = area.y + 4.0;

    let color_js: [u8; 4] = [245, 166, 35, 255];
    let color_layout: [u8; 4] = [138, 120, 248, 255];
    let color_paint: [u8; 4] = pal.ok_green;
    let color_gpu: [u8; 4] = pal.link;

    // Optional Live Stall Alert Banner at the top when the tab main thread is blocked >= 120 ms.
    let stall_ms = tab.live_stall_ms(now);
    if stall_ms >= 120 {
        let bh = 24.0;
        let alert_c = if stall_ms >= 1000 {
            pal.danger
        } else {
            pal.warning
        };
        p.fill_rounded_rect(
            left,
            y,
            width,
            bh,
            [6.0; 4],
            [alert_c[0], alert_c[1], alert_c[2], 36],
        );
        p.stroke_rounded_border(
            left,
            y,
            width,
            bh,
            [6.0; 4],
            [1.0; 4],
            [alert_c; 4],
        );
        let msg = s.perf_stalled_banner_label(&format_duration_ms(lang, u64::from(stall_ms)));
        let msg = address::elide(&msg, false, |t| {
            fonts.measure_text(t, FONT_MONO, 11.0, 600, false, 0.0) <= width - 14.0
        });
        p.draw_text(
            fonts,
            left + 7.0,
            y + 16.0,
            &msg,
            FONT_MONO,
            11.0,
            600,
            false,
            0.0,
            alert_c,
        );
        y += bh + 6.0;
    }

    // --- Section 1: Frame Budget & 60-Frame Stacked Sparkline ---
    p.draw_text(
        fonts,
        left,
        y + 11.0,
        s.perf_sec_budget,
        FONT_UI,
        11.5,
        700,
        false,
        0.0,
        pal.text,
    );
    let fps = perf.fps(now);
    let p95_us = perf.p95_frame_us();
    let drops = perf.dropped_frames();
    let stats_str = format!(
        "{fps} FPS · p95 {} · >16ms: {drops}",
        format_stage_us(lang, p95_us)
    );
    let sw = fonts.measure_text(&stats_str, FONT_MONO, 10.0, 500, false, 0.0);
    if right - sw > left + 115.0 {
        p.draw_text(
            fonts,
            right - sw,
            y + 11.0,
            &stats_str,
            FONT_MONO,
            10.0,
            500,
            false,
            0.0,
            if drops > 0 { pal.warning } else { pal.muted },
        );
    }
    y += 16.0;

    let chart_h = 44.0;
    p.fill_rounded_rect(left, y, width, chart_h, [6.0; 4], pal.omnibox_bg);
    p.stroke_rounded_border(
        left,
        y,
        width,
        chart_h,
        [6.0; 4],
        [1.0; 4],
        [pal.border; 4],
    );

    let max_sample_us = perf
        .history
        .iter()
        .map(FrameSample::total_us)
        .max()
        .unwrap_or(0)
        .max(33_334);
    let inner_x = left + 4.0;
    let inner_w = (width - 8.0).max(20.0);
    let inner_bottom = y + chart_h - 3.0;
    let inner_h = chart_h - 6.0;
    let slot_w = inner_w / (FRAME_HISTORY_CAP as f32);
    let bar_w = (slot_w - 1.0).max(1.5);
    let start_slot = FRAME_HISTORY_CAP.saturating_sub(perf.history.len());

    for (idx, sample) in perf.history.iter().enumerate() {
        let bx = inner_x + ((start_slot + idx) as f32) * slot_w;
        let mut cur_bottom = inner_bottom;
        let segment_us = [
            sample.js_us,
            sample.style_us.saturating_add(sample.layout_us),
            sample.paint_us,
            sample.ui_chrome_us.saturating_add(sample.present_us),
        ];
        let colors = [color_js, color_layout, color_paint, color_gpu];
        let heights = stacked_segment_heights(segment_us, max_sample_us, inner_h);
        for (h, seg_col) in heights.into_iter().zip(colors) {
            if h > 0.2 {
                p.fill_rect(bx, cur_bottom - h, bar_w, h, seg_col);
                cur_bottom -= h;
            }
        }
    }

    // Horizontal 16.7 ms (60 FPS) budget reference line across sparkline.
    let budget_y = inner_bottom - (BUDGET_60FPS_US as f32 / max_sample_us as f32) * inner_h;
    if budget_y >= y + 3.0 && budget_y <= inner_bottom {
        p.fill_rect(
            inner_x,
            budget_y,
            inner_w,
            1.0,
            [pal.warning[0], pal.warning[1], pal.warning[2], 145],
        );
    }
    y += chart_h + 8.0;

    // --- Section 2: Pipeline Stage Breakdown ---
    p.draw_text(
        fonts,
        left,
        y + 11.0,
        s.perf_sec_stages,
        FONT_UI,
        11.5,
        700,
        false,
        0.0,
        pal.text,
    );
    y += 16.0;

    let js_total_us = snap
        .js_eval_us
        .saturating_add(snap.js_timers_us)
        .saturating_add(snap.js_raf_us)
        .saturating_add(snap.js_events_us)
        .saturating_add(snap.js_microtasks_obs_us)
        .saturating_add(snap.js_gc_us);
    let ui_gpu_us = perf.ui_chrome_us.saturating_add(perf.present_us);
    let stage_scale_us = js_total_us
        .max(snap.style_us)
        .max(snap.layout_us)
        .max(snap.paint_us)
        .max(ui_gpu_us)
        .max(BUDGET_60FPS_US);

    let draw_stage_row = |p: &mut Painter,
                          fonts: &mut FontSystem,
                          y: f32,
                          label: &str,
                          us: u32,
                          extra: &str,
                          bar_color: [u8; 4]| {
        let label_w = 78.0;
        p.draw_text(
            fonts,
            left,
            y + 11.0,
            label,
            FONT_UI,
            11.0,
            600,
            false,
            0.0,
            pal.text,
        );
        let val_text = if extra.is_empty() {
            format_stage_us(lang, us)
        } else {
            format!("{} · {extra}", format_stage_us(lang, us))
        };
        let vw = fonts.measure_text(&val_text, FONT_MONO, 10.0, 400, false, 0.0);
        let bar_x = left + label_w;
        let bar_max_w = (right - vw - 8.0 - bar_x).max(24.0);
        p.fill_rounded_rect(bar_x, y + 3.0, bar_max_w, 8.0, [3.0; 4], pal.omnibox_bg);
        let fill_w = if us == 0 {
            0.0
        } else {
            ((us as f32 / stage_scale_us as f32) * bar_max_w).max(2.0).min(bar_max_w)
        };
        if fill_w > 0.0 {
            p.fill_rounded_rect(bar_x, y + 3.0, fill_w, 8.0, [3.0; 4], bar_color);
        }
        p.draw_text(
            fonts,
            right - vw,
            y + 11.0,
            &val_text,
            FONT_MONO,
            10.0,
            400,
            false,
            0.0,
            if us > BUDGET_60FPS_US {
                pal.warning
            } else {
                pal.muted
            },
        );
    };

    draw_stage_row(p, fonts, y, "JavaScript", js_total_us, "", color_js);
    y += 15.0;

    // Compact JS sub-stages line (eval, timers, rAF, events, microtasks/obs, GC).
    let js_sub = format!(
        "eval {:.1} · tmr {:.1} · rAF {:.1} · evt {:.1} · obs {:.1} · GC {:.1} {}",
        snap.js_eval_us as f64 / 1000.0,
        snap.js_timers_us as f64 / 1000.0,
        snap.js_raf_us as f64 / 1000.0,
        snap.js_events_us as f64 / 1000.0,
        snap.js_microtasks_obs_us as f64 / 1000.0,
        snap.js_gc_us as f64 / 1000.0,
        s.unit_ms,
    );
    let js_sub_elided = address::elide(&js_sub, false, |t| {
        fonts.measure_text(t, FONT_MONO, 9.5, 400, false, 0.0) <= width - 8.0
    });
    p.draw_text(
        fonts,
        left + 6.0,
        y + 9.5,
        &js_sub_elided,
        FONT_MONO,
        9.5,
        400,
        false,
        0.0,
        pal.muted,
    );
    y += 14.0;

    draw_stage_row(
        p,
        fonts,
        y,
        s.perf_stage_style,
        snap.style_us,
        &format!("#{}", snap.style_recalcs),
        color_layout,
    );
    y += 16.0;

    draw_stage_row(
        p,
        fonts,
        y,
        s.perf_strip_layout,
        snap.layout_us,
        &format!("#{}", snap.layout_passes),
        color_layout,
    );
    y += 16.0;

    let paint_extra = if snap.gpu_nv12_active {
        format!(
            "blit {}% · dirty {}% · NV12",
            snap.scroll_blit_hit_pct, snap.dirty_pixels_pct
        )
    } else {
        format!(
            "blit {}% · dirty {}%",
            snap.scroll_blit_hit_pct, snap.dirty_pixels_pct
        )
    };
    draw_stage_row(
        p,
        fonts,
        y,
        s.perf_strip_paint,
        snap.paint_us,
        &paint_extra,
        color_paint,
    );
    y += 16.0;

    draw_stage_row(
        p,
        fonts,
        y,
        s.perf_stage_ui_gpu,
        ui_gpu_us,
        perf.present_mode.tag(),
        color_gpu,
    );
    y += 20.0;

    // --- Section 3: Document Complexity & Memory ---
    p.fill_rect(left, y, width, 1.0, pal.border);
    y += 6.0;
    p.draw_text(
        fonts,
        left,
        y + 11.0,
        s.perf_sec_memory,
        FONT_UI,
        11.5,
        700,
        false,
        0.0,
        pal.text,
    );
    y += 16.0;

    let dom_line = s.perf_dom_counts_label(snap.dom_nodes, snap.styled_nodes, snap.layout_boxes);
    p.draw_text(
        fonts,
        left,
        y + 10.5,
        &dom_line,
        FONT_MONO,
        10.0,
        400,
        false,
        0.0,
        pal.text,
    );
    y += 14.5;

    let fw_line = format!(
        "{} · IMG: {}",
        s.perf_frames_workers_label(snap.active_subframes, snap.active_workers),
        snap.decoded_images
    );
    p.draw_text(
        fonts,
        left,
        y + 10.5,
        &fw_line,
        FONT_MONO,
        10.0,
        400,
        false,
        0.0,
        pal.muted,
    );
    y += 16.0;

    let draw_mem_meter = |p: &mut Painter,
                          fonts: &mut FontSystem,
                          y: f32,
                          label: &str,
                          used_bytes: u64,
                          cap_bytes: u64,
                          value_str: &str| {
        let label_w = 104.0;
        p.draw_text(
            fonts,
            left,
            y + 10.5,
            label,
            FONT_UI,
            10.5,
            500,
            false,
            0.0,
            pal.text,
        );
        let vw = fonts.measure_text(value_str, FONT_MONO, 10.0, 400, false, 0.0);
        let bar_x = left + label_w;
        let bar_w = (right - vw - 8.0 - bar_x).max(20.0);
        p.fill_rounded_rect(bar_x, y + 3.0, bar_w, 7.0, [3.0; 4], pal.omnibox_bg);
        let frac = if cap_bytes == 0 {
            0.0
        } else {
            (used_bytes as f32 / cap_bytes as f32).max(0.0).min(1.0)
        };
        if used_bytes > 0 {
            let c = if frac > 0.85 {
                pal.danger
            } else if frac > 0.65 {
                pal.warning
            } else {
                pal.ok_green
            };
            p.fill_rounded_rect(bar_x, y + 3.0, (frac * bar_w).max(2.0), 7.0, [3.0; 4], c);
        }
        p.draw_text(
            fonts,
            right - vw,
            y + 10.5,
            value_str,
            FONT_MONO,
            10.0,
            400,
            false,
            0.0,
            pal.muted,
        );
    };

    let (ram_ws, ram_priv) = tab.cached_memory_bytes();
    let ram_used = ram_ws.max(ram_priv);
    let ram_limit = crate::tab::tab_memory_limit_bytes();
    let ram_label = if right - left >= 420.0 && ram_priv > 0 && ram_priv != ram_ws {
        format!(
            "{} ({}) / {}",
            format_bytes(lang, ram_ws),
            format_bytes(lang, ram_priv),
            format_bytes(lang, ram_limit),
        )
    } else {
        format!(
            "{} / {}",
            format_bytes(lang, ram_used),
            format_bytes(lang, ram_limit),
        )
    };
    draw_mem_meter(
        p,
        fonts,
        y,
        s.perf_ram_tab,
        ram_used,
        ram_limit,
        &ram_label,
    );
    y += 15.0;

    let js_heap_str = format!(
        "{} ({} obj)",
        format_bytes(lang, snap.js_heap_bytes),
        snap.js_live_objects
    );
    draw_mem_meter(
        p,
        fonts,
        y,
        s.perf_js_heap,
        snap.js_heap_bytes,
        256 * 1024 * 1024,
        &js_heap_str,
    );
    y += 15.0;

    let media_str = format_bytes(lang, snap.image_media_bytes);
    draw_mem_meter(
        p,
        fonts,
        y,
        s.perf_images_media,
        snap.image_media_bytes,
        256 * 1024 * 1024,
        &media_str,
    );
    y += 19.0;

    // --- Section 4: Long Tasks & Slow Frames Log ---
    if y + 40.0 > area.bottom() {
        return;
    }
    p.fill_rect(left, y, width, 1.0, pal.border);
    y += 5.0;

    let head_title = if snap.long_tasks.is_empty() {
        s.perf_sec_long_tasks.to_owned()
    } else {
        format!("{} ({})", s.perf_sec_long_tasks, snap.long_tasks.len())
    };
    p.draw_text(
        fonts,
        left,
        y + 13.0,
        &head_title,
        FONT_UI,
        11.5,
        700,
        false,
        0.0,
        pal.text,
    );

    let clear_tw = fonts.measure_text(s.devtools_console_clear, FONT_UI, 10.5, 600, false, 0.0);
    let clear_w = (clear_tw + 14.0).ceil();
    let clear_r = Rect {
        x: right - clear_w,
        y,
        width: clear_w,
        height: 20.0,
    };
    let clear_hov = clear_r.contains(mouse.0, mouse.1);
    p.fill_rounded_rect(
        clear_r.x,
        clear_r.y,
        clear_r.width,
        clear_r.height,
        [5.0; 4],
        if clear_hov {
            pal.btn_hover
        } else {
            pal.omnibox_bg
        },
    );
    p.stroke_rounded_border(
        clear_r.x,
        clear_r.y,
        clear_r.width,
        clear_r.height,
        [5.0; 4],
        [1.0; 4],
        [pal.border; 4],
    );
    let clear_base_y = text_baseline(fonts, clear_r, 10.5);
    p.draw_text(
        fonts,
        clear_r.x + 7.0,
        clear_base_y,
        s.devtools_console_clear,
        FONT_UI,
        10.5,
        600,
        false,
        0.0,
        pal.text,
    );
    hits.clear_btn = clear_r;
    y += 23.0;

    let list_h = (area.bottom() - y - 2.0).max(18.0);
    hits.long_tasks_rect = Rect {
        x: left,
        y,
        width,
        height: list_h,
    };

    if snap.long_tasks.is_empty() {
        p.draw_text(
            fonts,
            left,
            y + 16.0,
            s.perf_long_tasks_empty,
            FONT_MONO,
            10.5,
            400,
            false,
            0.0,
            pal.muted,
        );
        return;
    }

    let row_h = 18.0f32;
    let visible_rows = ((list_h / row_h).floor() as usize).max(1);
    let max_scroll = snap.long_tasks.len().saturating_sub(visible_rows);
    hits.max_long_task_scroll = max_scroll;
    let scroll = perf.long_task_scroll.min(max_scroll);

    let ordered: Vec<&PerfLongTask> = snap.long_tasks.iter().rev().collect();
    let mut ry = y;
    for rec in ordered.iter().copied().skip(scroll).take(visible_rows) {
        if ry + row_h > area.bottom() + 0.5 {
            break;
        }
        let sev_color = if rec.is_long_task || rec.duration_us >= LONG_TASK_US {
            pal.danger
        } else {
            pal.warning
        };
        p.fill_rounded_rect(left, ry + 4.0, 5.0, row_h - 8.0, [2.0; 4], sev_color);

        let dur_s = format_stage_us(lang, rec.duration_us);
        let tag = stage_tag(rec.stage);
        let prefix = format!("{dur_s:>7} [{tag}] ");
        p.draw_text(
            fonts,
            left + 9.0,
            ry + 12.5,
            &prefix,
            FONT_MONO,
            10.0,
            600,
            false,
            0.0,
            sev_color,
        );
        let pw = fonts.measure_text(&prefix, FONT_MONO, 10.0, 600, false, 0.0);
        let detail_x = left + 9.0 + pw;
        let detail_room = (right - 6.0 - detail_x).max(12.0);
        let detail_clean = crate::storage::links::text(&rec.detail, 140);
        let detail_elided = address::elide(&detail_clean, false, |t| {
            fonts.measure_text(t, FONT_MONO, 10.0, 400, false, 0.0) <= detail_room
        });
        p.draw_text(
            fonts,
            detail_x,
            ry + 12.5,
            &detail_elided,
            FONT_MONO,
            10.0,
            400,
            false,
            0.0,
            pal.text,
        );
        ry += row_h;
    }

    if ordered.len() > visible_rows {
        let thumb_h =
            ((visible_rows as f32 / ordered.len() as f32) * list_h).max(14.0).min(list_h);
        let frac = if max_scroll == 0 {
            0.0
        } else {
            scroll as f32 / max_scroll as f32
        };
        let thumb_y = y + frac * (list_h - thumb_h);
        p.fill_rounded_rect(right - 3.0, thumb_y, 3.0, thumb_h, [1.5; 4], pal.border);
    }
}
