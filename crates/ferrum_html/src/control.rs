//! Form control state shared by the DOM, layout and native input.
use crate::ElementData;
use std::cmp::Ordering;
use std::ops::Range;

/// Sanitized numeric range parameters for `<input type="range">` per HTML §4.10.5.1.13.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RangeSpec {
    pub min: f64,
    pub max: f64,
    /// Step base per HTML §4.10.5.1.13: `min` attribute if valid, else `value` content attribute if valid, else `0.0`.
    pub step_base: f64,
    /// `None` represents `step="any"`.
    pub step: Option<f64>,
    pub step_decimals: u32,
}

fn parse_finite_f64(raw: Option<&str>) -> Option<f64> {
    raw?.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Parses a floating-point attribute prefix per HTML §2.3.4.4
/// ("rules for parsing floating-point number values").
fn parse_html_f64(raw: Option<&str>) -> Option<f64> {
    let s = raw?;
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len()
        && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\x0c' | b'\r')
    {
        i += 1;
    }
    let start = i;
    if i < bytes.len() && matches!(bytes[i], b'+' | b'-') {
        i += 1;
    }
    let mut int_digits = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        int_digits += 1;
    }
    let mut frac_digits = 0usize;
    if i < bytes.len() && bytes[i] == b'.' {
        if i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
                frac_digits += 1;
            }
        } else if int_digits == 0 {
            return None;
        }
    }
    if int_digits == 0 && frac_digits == 0 {
        return None;
    }
    let mut end = i;
    if i < bytes.len() && matches!(bytes[i], b'e' | b'E') {
        let mut j = i + 1;
        if j < bytes.len() && matches!(bytes[j], b'+' | b'-') {
            j += 1;
        }
        let mut exp_digits = 0usize;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
            exp_digits += 1;
        }
        if exp_digits > 0 {
            end = j;
        }
    }
    s[start..end]
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| if v == 0.0 { 0.0 } else { v })
}

/// Rounds halfway ties toward `+infinity` (HTML §4.10.5.1.13 chooses the greater valid step).
fn round_half_up(x: f64) -> f64 {
    let f = x.floor();
    if x - f >= 0.5 { f + 1.0 } else { f }
}

fn decimal_places(raw: Option<&str>) -> u32 {
    let Some(s) = raw.map(str::trim) else {
        return 0;
    };
    let (mantissa, exp) = match s.find(['e', 'E']) {
        Some(idx) => {
            let e = s[idx + 1..].parse::<i32>().unwrap_or(0);
            (&s[..idx], e)
        }
        None => (s, 0),
    };
    let frac = match mantissa.find('.') {
        Some(dot) => mantissa[dot + 1..].trim_end_matches('0').len() as i32,
        None => 0,
    };
    frac.saturating_sub(exp).clamp(0, 400) as u32
}

/// Exact Euclidean remainder `a mod step` in `[0, step)`.
/// `f64::rem_euclid` uses exact IEEE-754 remainder (`%`) without cancellation.
fn exact_rem(a: f64, step: f64) -> f64 {
    let r = a.rem_euclid(step);
    if !r.is_finite() || r >= step { 0.0 } else { r }
}

impl RangeSpec {
    /// Shifts `step_base` by an exact integer multiple of `step` into `[0, step)`
    /// whenever `step_base` is far enough from `target` to cause floating-point
    /// cancellation in `target - step_base` (e.g. `value="10000000000000000"` with
    /// `step="1"` and `0..100` bounds).
    pub fn normalized_step_base(target: f64, step_base: f64, step: f64) -> f64 {
        if !step.is_finite() || step <= 0.0 {
            return step_base;
        }
        let diff = target - step_base;
        let dist_steps = if diff.is_finite() {
            diff.abs() / step
        } else {
            let half_step = step * 0.5;
            if half_step > 0.0 {
                (target * 0.5 - step_base * 0.5).abs() / half_step
            } else {
                f64::INFINITY
            }
        };
        if dist_steps <= 1e6 {
            step_base
        } else {
            exact_rem(step_base, step)
        }
    }

    pub fn default_value(&self) -> f64 {
        if self.max <= self.min {
            if self.min == 0.0 { 0.0 } else { self.min }
        } else {
            // Compute midpoint without overflowing `max - min` for extreme bounds (e.g. -1e308..1e308).
            let mid = self.min * 0.5 + self.max * 0.5;
            self.sanitize_finite(mid)
        }
    }

    pub fn sanitize(&self, value: f64) -> f64 {
        if !value.is_finite() {
            return self.default_value();
        }
        self.sanitize_finite(value)
    }

    fn sanitize_finite(&self, value: f64) -> f64 {
        if self.max <= self.min {
            return if self.min == 0.0 { 0.0 } else { self.min };
        }
        let clamped = value.clamp(self.min, self.max);
        let snapped = if let Some(step) = self.step {
            let base = Self::normalized_step_base(clamped, self.step_base, step);
            let half_step = step * 0.5;
            let step_ratio = |x: f64| -> f64 {
                let diff = x - base;
                if diff.is_finite() {
                    let q = diff / step;
                    if q.is_finite() {
                        return q;
                    }
                }
                if half_step > 0.0 {
                    (x * 0.5 - base * 0.5) / half_step
                } else {
                    f64::INFINITY
                }
            };
            let val_q = step_ratio(clamped);
            if val_q.is_finite() {
                let min_q = step_ratio(self.min);
                let max_q = step_ratio(self.max);
                let min_k = if min_q.is_finite() {
                    (min_q - 1e-12).ceil()
                } else if min_q.is_sign_negative() {
                    f64::NEG_INFINITY
                } else {
                    return if clamped == 0.0 { 0.0 } else { clamped };
                };
                let max_k = if max_q.is_finite() {
                    (max_q + 1e-12).floor()
                } else if max_q.is_sign_positive() {
                    f64::INFINITY
                } else {
                    return if clamped == 0.0 { 0.0 } else { clamped };
                };
                if min_k <= max_k {
                    let n = round_half_up(val_q).clamp(min_k, max_k);
                    let raw = base + n * step;
                    let mut v = if raw.is_finite() {
                        raw.clamp(self.min, self.max)
                    } else {
                        let half_v = base * 0.5 + n * half_step;
                        let combined = half_v + half_v;
                        if combined.is_finite() {
                            combined.clamp(self.min, self.max)
                        } else {
                            clamped
                        }
                    };
                    if self.step_decimals <= 10 && step >= 1e-10 && v.abs() < 1e14 {
                        let factor = 10f64.powi(self.step_decimals as i32);
                        let rounded = (v * factor).round() / factor;
                        if (rounded - v).abs() <= 1e-9 * step {
                            v = rounded.clamp(self.min, self.max);
                        }
                    }
                    v
                } else {
                    clamped
                }
            } else {
                clamped
            }
        } else {
            clamped
        };
        if snapped == 0.0 { 0.0 } else { snapped }
    }

    pub fn format(&self, value: f64) -> String {
        let v = self.sanitize(value);
        if let Some(step) = self.step
            && self.step_decimals <= 10
            && step >= 1e-10
            && v.abs() < 1e14
        {
            let factor = 10f64.powi(self.step_decimals as i32);
            let rounded = (v * factor).round() / factor;
            if (rounded - v).abs() <= 1e-9 * step {
                let prec = self.step_decimals as usize;
                let mut s = format!("{v:.prec$}");
                if prec > 0 && s.contains('.') {
                    while s.ends_with('0') {
                        s.pop();
                    }
                    if s.ends_with('.') {
                        s.pop();
                    }
                }
                if s == "-0" {
                    return String::from("0");
                }
                return s;
            }
        }
        format!("{v}")
    }

    pub fn fraction(&self, value: f64) -> f32 {
        if self.max <= self.min {
            0.0
        } else {
            let span = self.max - self.min;
            let frac = if span.is_finite() && span > 0.0 {
                (value - self.min) / span
            } else {
                let half_span = self.max * 0.5 - self.min * 0.5;
                if half_span.is_finite() && half_span > 0.0 {
                    (value * 0.5 - self.min * 0.5) / half_span
                } else {
                    0.0
                }
            };
            frac.clamp(0.0, 1.0) as f32
        }
    }

    pub fn value_from_fraction(&self, frac: f32) -> f64 {
        let f = (frac as f64).clamp(0.0, 1.0);
        let span = self.max - self.min;
        let raw = if span.is_finite() {
            self.min + f * span
        } else {
            let half_span = self.max * 0.5 - self.min * 0.5;
            let half_v = self.min * 0.5 + f * half_span;
            (half_v + half_v).clamp(self.min, self.max)
        };
        self.sanitize_finite(raw)
    }

    pub fn step_delta(&self) -> f64 {
        self.step.unwrap_or_else(|| {
            let span = self.max - self.min;
            if span.is_finite() && span > 0.0 {
                span / 100.0
            } else {
                let half_span = self.max * 0.5 - self.min * 0.5;
                if half_span.is_finite() && half_span > 0.0 {
                    half_span / 50.0
                } else {
                    1.0
                }
            }
        })
    }

    pub fn page_delta(&self) -> f64 {
        let step = self.step_delta();
        let span = self.max - self.min;
        let tenth = if span.is_finite() {
            span * 0.1
        } else {
            (self.max * 0.5 - self.min * 0.5) * 0.2
        };
        if let Some(s) = self.step {
            let steps = (tenth / s).round().max(1.0);
            let delta = steps * s;
            if delta.is_finite() { delta } else { tenth.max(s) }
        } else {
            tenth.max(step)
        }
    }

    pub fn step_by(&self, current: f64, delta: f64) -> f64 {
        let raw = current + delta;
        if raw.is_finite() {
            self.sanitize_finite(raw)
        } else if raw.is_sign_positive() {
            self.sanitize_finite(self.max)
        } else if raw.is_sign_negative() {
            self.sanitize_finite(self.min)
        } else {
            self.default_value()
        }
    }
}

/// `<input type>` value-model categories handled by the shared control code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemporalKind {
    Date,
    Time,
    DateTimeLocal,
    Month,
    Week,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    Number,
    Range,
    Temporal(TemporalKind),
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepError {
    NotSteppable,
    NoStep,
}

/// Result of a keyboard segment edit. Only `ValueChanged` fires `input`/`change`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentOutcome {
    Unchanged,
    StateOnly,
    ValueChanged,
}

const DAY_MS: i64 = 86_400_000;
const MIN_DATE_MS: i64 = -62_135_596_800_000; // 0001-01-01
const MAX_DATE_MS: i64 = 8_640_000_000_000_000; // 275760-09-13
const MIN_TIME_MS: i64 = 0;
const MAX_TIME_MS: i64 = 86_399_999;
const MIN_MONTHS: i64 = (1 - 1970) * 12; // 0001-01
const MAX_MONTHS: i64 = (275760 - 1970) * 12 + 8; // 275760-09
const WEEK_DEFAULT_BASE_MS: i64 = -259_200_000; // 1969-12-29, start of 1970-W01
const MAX_WEEK_MS: i64 = 8_639_999_568_000_000; // 275760-W37 start (275760-09-08)
const MS_PER_MINUTE: i128 = 60_000;
// Strictly larger than MAX_DATE_MS - MIN_DATE_MS (~8.702e15 ms), a multiple
// of MS_PER_MINUTE for time formatting, and small enough that multiplying by
// any i64 step count stays within i128.
const OVERSIZED_TEMPORAL_STEP: i128 = 60_000_000_000_000_000;

const SEGMENT_NONE: u32 = u32::MAX;
const F_YEAR: usize = 0;
const F_MONTH: usize = 1;
const F_DAY: usize = 2;
const F_HOUR: usize = 3;
const F_MINUTE: usize = 4;
const F_SECOND: usize = 5;
const F_WEEK: usize = 6;
const F_MS: usize = 7;

fn is_leap_year(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Exact Howard Hinnant civil-to-days since Unix epoch (1970-01-01 = 0).
fn days_from_civil(year: i64, month1: i64, day1: i64) -> i64 {
    let y = year - i64::from(month1 <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (month1 + if month1 > 2 { -3 } else { 9 }) + 2) / 5 + day1 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(m <= 2), m, d)
}

/// Sunday-based weekday (0 = Sunday) for days since Unix epoch.
fn weekday_sun(days: i64) -> i64 {
    (days + 4).rem_euclid(7)
}

/// Monday-based weekday (0 = Monday) for days since Unix epoch.
fn weekday_mon(days: i64) -> i64 {
    (days + 3).rem_euclid(7)
}

/// Start (Monday) of ISO week `week` in ISO week-year `year`, as days since epoch.
fn iso_week_start_days(year: i64, week: i64) -> Option<i64> {
    let jan1 = days_from_civil(year, 1, 1);
    let mut offset = 1 - weekday_sun(jan1);
    if offset <= -4 {
        offset += 7;
    }
    Some(jan1 + offset + (week - 1) * 7)
}

fn iso_weeks_in_year(year: i64) -> i64 {
    let jan1 = days_from_civil(year, 1, 1);
    let wd = weekday_mon(jan1);
    if wd == 3 || (wd == 2 && is_leap_year(year)) {
        53
    } else {
        52
    }
}

fn parse_year_prefix(s: &str) -> Option<i64> {
    if s.len() < 4 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year = s.parse::<i64>().ok()?;
    (1..=275_760).contains(&year).then_some(year)
}

fn parse_two_digits(s: &str) -> Option<i64> {
    if s.len() != 2 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<i64>().ok()
}

/// Parses a valid date string (`yyyy-MM-dd`, year 1..=275760, HTML date limits).
pub fn parse_date_string(s: &str) -> Option<(i64, i64, i64)> {
    let mut parts = s.split('-');
    let year = parse_year_prefix(parts.next()?)?;
    let month = parse_two_digits(parts.next()?)?;
    let day = parse_two_digits(parts.next()?)?;
    if parts.next().is_some() || !(1..=12).contains(&month) {
        return None;
    }
    if day < 1 || day > days_in_month(year, month) {
        return None;
    }
    if year == 275_760 && (month > 9 || (month == 9 && day > 13)) {
        return None;
    }
    Some((year, month, day))
}

#[derive(Debug, Clone, Copy)]
struct TimeParts {
    hour: u32,
    minute: u32,
    second: u32,
    has_second: bool,
    ms: u32,
    has_ms: bool,
}

fn parse_time_parts(s: &str) -> Option<TimeParts> {
    let b = s.as_bytes();
    let two = |i: usize| -> Option<u32> {
        if i + 2 <= b.len() && b[i].is_ascii_digit() && b[i + 1].is_ascii_digit() {
            Some(u32::from(b[i] - b'0') * 10 + u32::from(b[i + 1] - b'0'))
        } else {
            None
        }
    };
    if b.len() < 5 {
        return None;
    }
    let hour = two(0)?;
    if hour > 23 || b[2] != b':' {
        return None;
    }
    let minute = two(3)?;
    if minute > 59 {
        return None;
    }
    let mut idx = 5;
    let mut second = 0;
    let mut has_second = false;
    let mut ms = 0;
    let mut has_ms = false;
    if idx + 2 < b.len() && b[idx] == b':' {
        if let Some(sec) = two(idx + 1)
            && sec <= 59
        {
            second = sec;
            has_second = true;
            idx += 3;
            if idx < b.len() && b[idx] == b'.' {
                let start = idx + 1;
                let mut end = start;
                while end < b.len() && b[end].is_ascii_digit() {
                    end += 1;
                }
                let digits = end - start;
                if digits > 3 {
                    return None;
                }
                if digits > 0 {
                    let mut value = 0u32;
                    for &d in &b[start..end] {
                        value = value * 10 + u32::from(d - b'0');
                    }
                    ms = match digits {
                        1 => value * 100,
                        2 => value * 10,
                        _ => value,
                    };
                    has_ms = true;
                    idx = end;
                }
            }
        }
    }
    if idx != b.len() {
        return None;
    }
    Some(TimeParts {
        hour,
        minute,
        second,
        has_second,
        ms,
        has_ms,
    })
}

fn parse_datetime_local_parts(s: &str) -> Option<(i64, i64, i64, TimeParts)> {
    for (i, ch) in s.char_indices() {
        if ch != 'T' && ch != ' ' {
            continue;
        }
        if i == 0 || i + 1 >= s.len() {
            continue;
        }
        let Some((year, month, day)) = parse_date_string(&s[..i]) else {
            continue;
        };
        let Some(time) = parse_time_parts(&s[i + 1..]) else {
            continue;
        };
        if year == 275_760 && (month > 9 || (month == 9 && day > 13)) {
            continue;
        }
        if year == 275_760 && month == 9 && day == 13
            && (time.hour != 0 || time.minute != 0 || time.second != 0 || time.ms != 0)
        {
            continue;
        }
        return Some((year, month, day, time));
    }
    None
}

/// Parses a valid month string (`yyyy-MM`, year 1..=275760, month 01..=12).
pub fn parse_month_string(s: &str) -> Option<(i64, i64)> {
    let (year_s, month_s) = s.split_once('-')?;
    let year = parse_year_prefix(year_s)?;
    let month = parse_two_digits(month_s)?;
    if !(1..=12).contains(&month) {
        return None;
    }
    if year == 275_760 && month > 9 {
        return None;
    }
    Some((year, month))
}

/// Parses a valid ISO week string (`yyyy-Www`); validates the week number for the year.
pub fn parse_week_string(s: &str) -> Option<(i64, i64)> {
    let idx = s.find("-W")?;
    let year = parse_year_prefix(&s[..idx])?;
    let week = parse_two_digits(&s[idx + 2..])?;
    if !(1..=53).contains(&week) || week > iso_weeks_in_year(year) {
        return None;
    }
    if year == 275_760 && week > 37 {
        return None;
    }
    Some((year, week))
}

fn sanitize_datetime_local_string(s: &str) -> String {
    let Some((year, month, day, time)) = parse_datetime_local_parts(s) else {
        return String::new();
    };
    if time.ms != 0 {
        let mut frac = format!("{:03}", time.ms);
        while frac.ends_with('0') {
            frac.pop();
        }
        format!(
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{frac}",
            time.hour, time.minute, time.second
        )
    } else if time.second != 0 {
        format!(
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
            time.hour, time.minute, time.second
        )
    } else {
        format!(
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}",
            time.hour, time.minute
        )
    }
}

fn sanitize_temporal_value(kind: TemporalKind, proposed: &str) -> String {
    match kind {
        TemporalKind::Date => {
            if parse_date_string(proposed).is_some() {
                proposed.to_owned()
            } else {
                String::new()
            }
        }
        TemporalKind::Time => {
            if parse_time_parts(proposed).is_some() {
                proposed.to_owned()
            } else {
                String::new()
            }
        }
        TemporalKind::DateTimeLocal => sanitize_datetime_local_string(proposed),
        TemporalKind::Month => {
            if parse_month_string(proposed).is_some() {
                proposed.to_owned()
            } else {
                String::new()
            }
        }
        TemporalKind::Week => {
            if parse_week_string(proposed).is_some() {
                proposed.to_owned()
            } else {
                String::new()
            }
        }
    }
}

fn parse_valid_number(s: &str) -> Option<f64> {
    if s.is_empty() {
        return None;
    }
    let b = s.as_bytes();
    if !(b[0] == b'-' || b[0] == b'.' || b[0].is_ascii_digit()) || s.ends_with('.') {
        return None;
    }
    let mut i = 0;
    if b[i] == b'-' {
        i += 1;
    }
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let int_digits = i - int_start;
    let mut frac_digits = 0;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        frac_digits = i - frac_start;
    }
    if int_digits == 0 && frac_digits == 0 {
        return None;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return None;
        }
    }
    if i != b.len() {
        return None;
    }
    // Drop a dot with no following fractional digits before the exponent
    // (Chrome accepts `5.e1`, which ECMAScript Number() also accepts).
    let mut cleaned = String::with_capacity(s.len() + 1);
    for (idx, ch) in s.char_indices() {
        if ch == '.' {
            let next = b.get(idx + 1).copied();
            if next.is_some_and(|n| n == b'e' || n == b'E') {
                continue;
            }
        }
        cleaned.push(ch);
    }
    if cleaned.starts_with('.') {
        cleaned.insert(0, '0');
    } else if cleaned.starts_with("-.") {
        cleaned.insert(1, '0');
    }
    let value = cleaned.parse::<f64>().ok()?;
    if !value.is_finite() {
        return None;
    }
    Some(if value == 0.0 { 0.0 } else { value })
}


const DECIMAL_MAX_COEFFICIENT: u64 = 999_999_999_999_999_999;

/// Minimal decimal with Blink `WTF::Decimal` precision rules (coefficient
/// capped at 10^18, 18 significant digits for exponent alignment). Number
/// stepping uses this instead of f64 so exact values such as `1e17 + 1`
/// survive and `Decimal` formatting matches Chrome.
#[derive(Clone, Copy, Debug)]
struct Decimal {
    negative: bool,
    exponent: i32,
    coefficient: u64,
}

fn decimal_digit_count(mut value: u128) -> i32 {
    if value == 0 {
        return 1;
    }
    let mut digits = 0;
    while value > 0 {
        value /= 10;
        digits += 1;
    }
    digits
}

fn decimal_scale(value: u128, places: u32) -> u128 {
    value * 10u128.pow(places)
}

impl Decimal {
    fn zero() -> Self {
        Self {
            negative: false,
            exponent: 0,
            coefficient: 0,
        }
    }

    fn one() -> Self {
        Self {
            negative: false,
            exponent: 0,
            coefficient: 1,
        }
    }

    fn from_u64(value: u64) -> Self {
        Self::normalize(false, 0, u128::from(value))
    }

    fn from_i64(value: i64) -> Self {
        Self::normalize(value < 0, 0, u128::from(value.unsigned_abs()))
    }

    fn normalize(negative: bool, mut exponent: i32, mut coefficient: u128) -> Self {
        if coefficient == 0 {
            return Self::zero();
        }
        while coefficient > u128::from(DECIMAL_MAX_COEFFICIENT) {
            coefficient /= 10;
            exponent += 1;
        }
        Self {
            negative,
            exponent,
            coefficient: coefficient as u64,
        }
    }

    fn parse(s: &str) -> Option<Self> {
        let parsed = parse_valid_number(s)?;
        if parsed == 0.0 {
            return Some(Self::zero());
        }
        let bytes = s.as_bytes();
        let mut i = 0;
        let negative = if bytes.first() == Some(&b'-') {
            i = 1;
            true
        } else {
            false
        };
        let mut digits = String::new();
        let mut fraction_digits = 0i64;
        let mut seen_dot = false;
        let mut explicit_exponent = 0i64;
        while i < bytes.len() {
            match bytes[i] {
                b'0'..=b'9' => {
                    digits.push(bytes[i] as char);
                    if seen_dot {
                        fraction_digits += 1;
                    }
                    i += 1;
                }
                b'.' => {
                    seen_dot = true;
                    i += 1;
                }
                b'e' | b'E' => {
                    i += 1;
                    let mut exponent_negative = false;
                    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                        exponent_negative = bytes[i] == b'-';
                        i += 1;
                    }
                    let start = i;
                    let mut value = 0i64;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        value = value
                            .saturating_mul(10)
                            .saturating_add(i64::from(bytes[i] - b'0'));
                        i += 1;
                    }
                    if start == i {
                        return None;
                    }
                    explicit_exponent = if exponent_negative { -value } else { value };
                    break;
                }
                _ => return None,
            }
        }
        let trimmed = digits.trim_start_matches('0');
        if trimmed.is_empty() {
            return Some(Self::zero());
        }
        let mut exponent = explicit_exponent.saturating_sub(fraction_digits);
        let mut coefficient = 0u64;
        let mut dropped = 0i64;
        for (index, byte) in trimmed.bytes().enumerate() {
            let digit = u64::from(byte - b'0');
            if coefficient <= (DECIMAL_MAX_COEFFICIENT - digit) / 10 {
                coefficient = coefficient * 10 + digit;
            } else {
                dropped = (trimmed.len() - index) as i64;
                break;
            }
        }
        exponent = exponent.saturating_add(dropped);
        if coefficient == 0 {
            return Some(Self::zero());
        }
        Some(Self {
            negative,
            exponent: exponent.clamp(-1_000_000, 1_000_000) as i32,
            coefficient,
        })
    }

    fn double_max() -> Self {
        Self::parse(&format!("{:e}", f64::MAX)).unwrap_or_else(Self::zero)
    }

    fn is_zero(self) -> bool {
        self.coefficient == 0
    }

    fn is_positive(self) -> bool {
        !self.negative && self.coefficient != 0
    }

    fn negate(self) -> Self {
        if self.is_zero() {
            Self::zero()
        } else {
            Self {
                negative: !self.negative,
                ..self
            }
        }
    }

    fn abs(self) -> Self {
        Self {
            negative: false,
            ..self
        }
    }

    fn compare_magnitude(a: Self, b: Self) -> Ordering {
        if a.is_zero() && b.is_zero() {
            return Ordering::Equal;
        }
        if a.is_zero() {
            return Ordering::Less;
        }
        if b.is_zero() {
            return Ordering::Greater;
        }
        let digits_a = decimal_digit_count(u128::from(a.coefficient));
        let digits_b = decimal_digit_count(u128::from(b.coefficient));
        let adjusted_a = a.exponent + digits_a - 1;
        let adjusted_b = b.exponent + digits_b - 1;
        if adjusted_a != adjusted_b {
            return adjusted_a.cmp(&adjusted_b);
        }
        let target = a.exponent.min(b.exponent);
        let scaled_a = decimal_scale(
            u128::from(a.coefficient),
            (a.exponent - target) as u32,
        );
        let scaled_b = decimal_scale(
            u128::from(b.coefficient),
            (b.exponent - target) as u32,
        );
        scaled_a.cmp(&scaled_b)
    }

    fn compare(self, other: Self) -> Ordering {
        if self.is_zero() && other.is_zero() {
            return Ordering::Equal;
        }
        if self.negative != other.negative {
            return if self.negative {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        let ordering = Self::compare_magnitude(self, other);
        if self.negative {
            ordering.reverse()
        } else {
            ordering
        }
    }

    fn align_operands(lhs: Self, rhs: Self) -> (u128, u128, i32) {
        let mut lhs_c = u128::from(lhs.coefficient);
        let mut rhs_c = u128::from(rhs.coefficient);
        let mut lhs_e = lhs.exponent;
        let mut rhs_e = rhs.exponent;
        let max_before_shift = u128::from(DECIMAL_MAX_COEFFICIENT / 10);
        if lhs_e > rhs_e {
            // Keep aligned operands within 18 significant digits (< 10^18),
            // matching Blink WTF::Decimal::AlignOperands so 1e18 - 1 == 1e18
            // while 1 + 1.000000000000000000 == 2.
            while lhs_e > rhs_e && lhs_c <= max_before_shift {
                lhs_c *= 10;
                lhs_e -= 1;
            }
            let diff = i64::from(lhs_e) - i64::from(rhs_e);
            if diff > 19 {
                rhs_c = 0;
            } else if diff > 0 {
                rhs_c /= 10u128.pow(diff as u32);
            }
            (lhs_c, rhs_c, lhs_e)
        } else {
            while rhs_e > lhs_e && rhs_c <= max_before_shift {
                rhs_c *= 10;
                rhs_e -= 1;
            }
            let diff = i64::from(rhs_e) - i64::from(lhs_e);
            if diff > 19 {
                lhs_c = 0;
            } else if diff > 0 {
                lhs_c /= 10u128.pow(diff as u32);
            }
            (lhs_c, rhs_c, rhs_e)
        }
    }

    fn add(self, other: Self) -> Self {
        if self.is_zero() {
            return other;
        }
        if other.is_zero() {
            return self;
        }
        let (scaled_self, scaled_other, target) = Self::align_operands(self, other);
        if scaled_other == 0 {
            return self;
        }
        if scaled_self == 0 {
            return other;
        }
        if self.negative == other.negative {
            Self::normalize(self.negative, target, scaled_self + scaled_other)
        } else if scaled_self == scaled_other {
            Self::zero()
        } else if scaled_self > scaled_other {
            Self::normalize(self.negative, target, scaled_self - scaled_other)
        } else {
            Self::normalize(other.negative, target, scaled_other - scaled_self)
        }
    }

    fn sub(self, other: Self) -> Self {
        self.add(other.negate())
    }

    fn mul(self, other: Self) -> Self {
        if self.is_zero() || other.is_zero() {
            return Self::zero();
        }
        Self::normalize(
            self.negative != other.negative,
            self.exponent.saturating_add(other.exponent),
            u128::from(self.coefficient) * u128::from(other.coefficient),
        )
    }

    fn div(self, other: Self) -> Self {
        if self.is_zero() || other.is_zero() {
            return Self::zero();
        }
        let negative = self.negative != other.negative;
        let mut num = u128::from(self.coefficient);
        let mut den = u128::from(other.coefficient);
        let mut x = num;
        let mut y = den;
        while y != 0 {
            let rest = x % y;
            x = y;
            y = rest;
        }
        num /= x;
        den /= x;
        let mut exponent = self.exponent.saturating_sub(other.exponent);
        if den == 1 {
            return Self::normalize(negative, exponent, num);
        }
        let (shift, integer_digits) = if num < den {
            let mut shifted = num;
            let mut count = 0i32;
            while shifted < den && count < 40 {
                shifted = shifted.saturating_mul(10);
                count += 1;
            }
            (count, 0)
        } else {
            (0, decimal_digit_count(num / den))
        };
        let scale = if integer_digits == 0 {
            17 + shift
        } else {
            18 - integer_digits
        };
        if scale < 0 {
            return Self::zero();
        }
        let scaled = decimal_scale(num, scale as u32);
        let quotient = scaled / den;
        exponent = exponent.saturating_sub(scale);
        Self::normalize(negative, exponent, quotient)
    }

    fn integer_part_and_remainder(self) -> (u64, u64, u64) {
        let places = (-self.exponent) as u32;
        if places > 18 {
            return (0, self.coefficient, 0);
        }
        let divisor = 10u64.pow(places);
        (self.coefficient / divisor, self.coefficient % divisor, divisor)
    }

    fn floor(self) -> Self {
        if self.is_zero() || self.exponent >= 0 {
            return self;
        }
        let (quotient, remainder, _) = self.integer_part_and_remainder();
        let magnitude = if self.negative && remainder != 0 {
            quotient.saturating_add(1)
        } else {
            quotient
        };
        Self::normalize(self.negative, 0, u128::from(magnitude))
    }

    fn ceil(self) -> Self {
        if self.is_zero() || self.exponent >= 0 {
            return self;
        }
        let (quotient, remainder, _) = self.integer_part_and_remainder();
        let magnitude = if !self.negative && remainder != 0 {
            quotient.saturating_add(1)
        } else {
            quotient
        };
        Self::normalize(self.negative, 0, u128::from(magnitude))
    }

    fn round(self) -> Self {
        if self.is_zero() || self.exponent >= 0 {
            return self;
        }
        let (mut quotient, remainder, divisor) = self.integer_part_and_remainder();
        if divisor == 0 {
            return Self::zero();
        }
        if remainder.saturating_mul(2) >= divisor {
            quotient = quotient.saturating_add(1);
        }
        Self::normalize(self.negative, 0, u128::from(quotient))
    }

    fn serialize(self) -> String {
        if self.is_zero() {
            return "0".to_owned();
        }
        let mut out = String::new();
        if self.negative {
            out.push('-');
        }
        let mut original_exponent = self.exponent;
        let mut coefficient = self.coefficient;
        if original_exponent < 0 {
            const MAX_DIGITS: i32 = 15;
            let mut last_digit = 0u64;
            while decimal_digit_count(u128::from(coefficient)) > MAX_DIGITS {
                last_digit = coefficient % 10;
                coefficient /= 10;
                original_exponent += 1;
            }
            if last_digit >= 5 {
                coefficient = coefficient.saturating_add(1);
            }
            while original_exponent < 0 && coefficient != 0 && coefficient % 10 == 0 {
                coefficient /= 10;
                original_exponent += 1;
            }
        }
        let digits = coefficient.to_string();
        let coefficient_length = digits.len() as i32;
        let adjusted_exponent = original_exponent + coefficient_length - 1;
        if original_exponent <= 0 && adjusted_exponent >= -6 {
            if original_exponent == 0 {
                out.push_str(&digits);
                return out;
            }
            if adjusted_exponent >= 0 {
                for (index, ch) in digits.chars().enumerate() {
                    out.push(ch);
                    if index as i32 == adjusted_exponent {
                        out.push('.');
                    }
                }
                return out;
            }
            out.push_str("0.");
            let mut index = adjusted_exponent + 1;
            while index < 0 {
                out.push('0');
                index += 1;
            }
            out.push_str(&digits);
        } else {
            out.push_str(&digits[..1]);
            let mut length = digits.len();
            while length >= 2 && digits.as_bytes()[length - 1] == b'0' {
                length -= 1;
            }
            if length >= 2 {
                out.push('.');
                out.push_str(&digits[1..length]);
            }
            if adjusted_exponent != 0 {
                out.push_str(if adjusted_exponent < 0 { "e" } else { "e+" });
                out.push_str(&adjusted_exponent.to_string());
            }
        }
        out
    }
}

impl PartialEq for Decimal {
    fn eq(&self, other: &Self) -> bool {
        self.compare(*other) == Ordering::Equal
    }
}
impl Eq for Decimal {}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.compare(*other))
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        self.compare(*other)
    }
}

#[derive(Debug, Clone, Copy)]
struct NumberDecimalSpec {
    min: Decimal,
    max: Decimal,
    step: Decimal,
    step_base: Decimal,
}

impl NumberDecimalSpec {
    fn step_mismatch(self, value: Decimal) -> bool {
        let diff = value.sub(self.step_base).abs();
        let mantissa_bits = Decimal::from_u64(1u64 << 53);
        if diff.div(mantissa_bits) > self.step {
            return false;
        }
        let ratio = diff.div(self.step);
        let remainder = diff.sub(self.step.mul(ratio.round())).abs();
        let error = self.step.div(Decimal::from_u64(1u64 << 24));
        error < remainder && remainder < self.step.sub(error)
    }

    fn round_by_step(self, value: Decimal) -> Decimal {
        let units = value.sub(self.step_base).div(self.step).round();
        self.step_base.add(units.mul(self.step))
    }

    fn snapped_maximum(self) -> Option<Decimal> {
        if self.step_base.sub(self.step) == self.step_base {
            return None;
        }
        let divided = self.max.sub(self.step_base).div(self.step);
        let floored = divided.floor();
        let mut aligned = if divided == floored {
            self.max
        } else {
            self.step_base.add(floored.mul(self.step))
        };
        if aligned > self.max {
            aligned = aligned.sub(self.step);
        }
        if aligned < self.min {
            return None;
        }
        Some(aligned)
    }
}

/// User-typed number buffer: a trailing decimal separator is a valid in-progress
/// input (`1.`), while the IDL value reports the parsed prefix (`1`) like Chrome.
fn number_idl_source(raw: &str) -> &str {
    if raw.ends_with('.') {
        let prefix = &raw[..raw.len() - 1];
        if parse_valid_number(prefix).is_some() {
            return prefix;
        }
    }
    raw
}

fn number_buffer_valid(raw: &str) -> bool {
    raw.is_empty() || parse_valid_number(raw).is_some() || number_idl_source(raw) != raw
}

/// Characters accepted by the `<input type=number>` keyboard filter.
/// Chrome only starts a `beforeinput`/edit for these (digits, sign, exponent
/// and the locale decimal separator), ignoring other printable keys.
pub fn number_typing_char(ch: char, decimal_comma: bool) -> bool {
    match ch {
        '0'..='9' | '-' | '+' | 'e' | 'E' => true,
        '.' => !decimal_comma,
        ',' => decimal_comma,
        _ => false,
    }
}

/// Number value sanitization: keep the raw string only if it is a valid finite number.
pub fn sanitize_number_value(proposed: &str) -> String {
    if proposed.is_empty() {
        return String::new();
    }
    if parse_valid_number(proposed).is_some() {
        proposed.to_owned()
    } else {
        String::new()
    }
}

fn scientific_parts(abs: f64) -> (String, i32) {
    let sci = format!("{abs:e}");
    let (mantissa, exp_str) = sci.split_once('e').unwrap_or((sci.as_str(), "0"));
    let exp: i32 = exp_str.parse().unwrap_or(0);
    let mut digits = String::new();
    for c in mantissa.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
        }
    }
    while digits.len() > 1 && digits.ends_with('0') {
        digits.pop();
    }
    (digits, exp)
}

fn format_scientific(negative: bool, digits: &str, exp: i32) -> String {
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    out.push_str(&digits[..1]);
    if digits.len() > 1 {
        out.push('.');
        out.push_str(&digits[1..]);
    }
    out.push('e');
    if exp >= 0 {
        out.push('+');
    }
    out.push_str(&exp.to_string());
    out
}

/// ECMAScript Number::toString for f64 (used by valueAsNumber and number setting).
pub fn format_js_number(n: f64) -> String {
    if n.is_nan() {
        return String::from("NaN");
    }
    if n == f64::INFINITY {
        return String::from("Infinity");
    }
    if n == f64::NEG_INFINITY {
        return String::from("-Infinity");
    }
    if n == 0.0 {
        return String::from("0");
    }
    let negative = n.is_sign_negative();
    let abs = n.abs();
    let (digits, exp) = scientific_parts(abs);
    if abs < 1e-6 || abs >= 1e21 {
        return format_scientific(negative, &digits, exp);
    }
    let count = digits.len() as i32;
    let point = exp + 1;
    let mut out = String::new();
    if negative {
        out.push('-');
    }
    if point >= count {
        out.push_str(&digits);
        for _ in 0..(point - count) {
            out.push('0');
        }
    } else if point <= 0 {
        out.push_str("0.");
        for _ in 0..(-point) {
            out.push('0');
        }
        out.push_str(&digits);
    } else {
        out.push_str(&digits[..point as usize]);
        out.push('.');
        out.push_str(&digits[point as usize..]);
    }
    out
}

/// Blink `Decimal::ToString` formatting used for number step results.
/// Chrome serializes stepping results from its Decimal arithmetic, which
/// switches to scientific notation above the 10^18 coefficient cap (for
/// example stepUp on `1e20` yields `1e+20`, unlike JS Number::toString).
#[cfg(test)]
pub fn format_decimal_number(n: f64) -> String {
    if !n.is_finite() || n == 0.0 {
        return format_js_number(n);
    }
    match Decimal::parse(&format!("{n:e}")) {
        Some(decimal) => decimal.serialize(),
        None => format_js_number(n),
    }
}

fn number_step_mismatch_raw(value: f64, base: f64, step: f64) -> bool {
    if !(step > 0.0) || !value.is_finite() || !base.is_finite() {
        return false;
    }
    let diff = (value - base).abs();
    if !diff.is_finite() || diff / ((1u64 << 53) as f64) > step {
        return false;
    }
    let ratio = (value - base) / step;
    if !ratio.is_finite() {
        return false;
    }
    let remainder = ((value - base) - step * ratio.round()).abs();
    let error = step / 16_777_216.0;
    remainder > error && remainder < step - error
}

fn floor_div_i128(a: i128, b: i128) -> i128 {
    a.div_euclid(b)
}

fn ceil_div_i128(a: i128, b: i128) -> i128 {
    -((-a).div_euclid(b))
}

fn round_div_i128(a: i128, b: i128) -> i128 {
    let sign = if a < 0 { -1 } else { 1 };
    (a.abs() + b / 2) / b * sign
}

#[derive(Debug, Clone, Copy)]
struct NumberSpec {
    min: Option<f64>,
    max: Option<f64>,
    step: Option<f64>,
    step_base: f64,
}

#[derive(Debug, Clone, Copy)]
struct TemporalSpec {
    min: i128,
    max: i128,
    step: Option<i128>,
    step_base: i128,
}

impl TemporalSpec {
    fn step_mismatch(&self, value: i128) -> bool {
        // Unlike floating-point numbers, temporal units are exact even
        // when the step base is many years away from the entered value.
        self.step.is_some_and(|step| value.abs_diff(self.step_base) % (step as u128) != 0)
    }
}

fn temporal_parse_numeric(kind: TemporalKind, s: &str) -> Option<i128> {
    match kind {
        TemporalKind::Date => {
            let (y, m, d) = parse_date_string(s)?;
            Some(i128::from(days_from_civil(y, m, d)) * i128::from(DAY_MS))
        }
        TemporalKind::Time => {
            let t = parse_time_parts(s)?;
            Some(
                i128::from(t.hour) * 3_600_000
                    + i128::from(t.minute) * 60_000
                    + i128::from(t.second) * 1_000
                    + i128::from(t.ms),
            )
        }
        TemporalKind::DateTimeLocal => {
            let (y, m, d, t) = parse_datetime_local_parts(s)?;
            Some(
                i128::from(days_from_civil(y, m, d)) * i128::from(DAY_MS)
                    + i128::from(t.hour) * 3_600_000
                    + i128::from(t.minute) * 60_000
                    + i128::from(t.second) * 1_000
                    + i128::from(t.ms),
            )
        }
        TemporalKind::Month => {
            let (y, m) = parse_month_string(s)?;
            Some((i128::from(y) - 1970) * 12 + i128::from(m - 1))
        }
        TemporalKind::Week => {
            let (y, w) = parse_week_string(s)?;
            Some(i128::from(iso_week_start_days(y, w)?) * i128::from(DAY_MS))
        }
    }
}

/// Which meter region the current value falls into, relative to the optimum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeterQuality {
    Optimum,
    SubOptimum,
    EvenLessGood,
}

/// Sanitized `<meter>` parameters per HTML §4.10.14 and Chrome 159
/// measurements.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeterSpec {
    pub min: f64,
    pub max: f64,
    pub low: f64,
    pub high: f64,
    pub optimum: f64,
    pub value: f64,
}

impl MeterSpec {
    /// Fraction of the track filled by the current value.
    pub fn fraction(&self) -> f32 {
        if self.max <= self.min {
            return 0.0;
        }
        let span = self.max - self.min;
        let frac = if span.is_finite() && span > 0.0 {
            (self.value - self.min) / span
        } else {
            let half_span = self.max * 0.5 - self.min * 0.5;
            if half_span.is_finite() && half_span > 0.0 {
                (self.value * 0.5 - self.min * 0.5) / half_span
            } else {
                0.0
            }
        };
        frac.clamp(0.0, 1.0) as f32
    }

    fn region(&self, value: f64) -> u8 {
        // Chrome 159: strict comparisons normally place `low` in the middle
        // region and `high` in the middle region too, except that a boundary
        // equal to `low` moves into the lower region when optimum < low, and
        // `high` moves into the upper region when optimum > high.
        if value < self.low || (value == self.low && self.optimum < self.low) {
            0
        } else if value > self.high || (value == self.high && self.optimum > self.high) {
            2
        } else {
            1
        }
    }

    pub fn quality(&self) -> MeterQuality {
        let optimum_region = self.region(self.optimum);
        let value_region = self.region(self.value);
        if optimum_region == value_region {
            MeterQuality::Optimum
        } else if matches!((optimum_region, value_region), (0, 2) | (2, 0)) {
            MeterQuality::EvenLessGood
        } else {
            MeterQuality::SubOptimum
        }
    }
}

fn temporal_default_bounds(kind: TemporalKind) -> (i128, i128) {
    match kind {
        TemporalKind::Date => (i128::from(MIN_DATE_MS), i128::from(MAX_DATE_MS)),
        TemporalKind::Time => (i128::from(MIN_TIME_MS), i128::from(MAX_TIME_MS)),
        TemporalKind::DateTimeLocal => (i128::from(MIN_DATE_MS), i128::from(MAX_DATE_MS)),
        TemporalKind::Month => (i128::from(MIN_MONTHS), i128::from(MAX_MONTHS)),
        TemporalKind::Week => (i128::from(MIN_DATE_MS), i128::from(MAX_WEEK_MS)),
    }
}

fn temporal_default_base(kind: TemporalKind) -> i128 {
    match kind {
        TemporalKind::Week => i128::from(WEEK_DEFAULT_BASE_MS),
        _ => 0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SecondFormat {
    None,
    Second,
    Millisecond,
}

fn time_format_for_step(step: Option<i128>) -> SecondFormat {
    match step {
        None => SecondFormat::None,
        Some(ms) if ms % i128::from(MS_PER_MINUTE) == 0 => SecondFormat::None,
        Some(ms) if ms % 1_000 == 0 => SecondFormat::Second,
        Some(_) => SecondFormat::Millisecond,
    }
}

fn format_time_parts(hour: i64, minute: i64, second: i64, ms: i64, format: SecondFormat) -> String {
    let mut effective = format;
    if ms != 0 {
        effective = SecondFormat::Millisecond;
    } else if matches!(format, SecondFormat::None) && second != 0 {
        effective = SecondFormat::Second;
    }
    match effective {
        SecondFormat::None => format!("{hour:02}:{minute:02}"),
        SecondFormat::Second => format!("{hour:02}:{minute:02}:{second:02}"),
        SecondFormat::Millisecond => format!("{hour:02}:{minute:02}:{second:02}.{ms:03}"),
    }
}

fn temporal_serialize(kind: TemporalKind, value: i128, step: Option<i128>) -> String {
    match kind {
        TemporalKind::Date => {
            if value < i128::from(MIN_DATE_MS) || value > i128::from(MAX_DATE_MS) {
                return String::new();
            }
            let days = value.div_euclid(i128::from(DAY_MS)) as i64;
            let (year, month, day) = civil_from_days(days);
            if year < 1 || year > 275_760 || month < 1 || month > 12 || day < 1 {
                return String::new();
            }
            if year == 275_760 && (month > 9 || (month == 9 && day > 13)) {
                return String::new();
            }
            format!("{year:04}-{month:02}-{day:02}")
        }
        TemporalKind::Time => {
            if value < i128::from(MIN_TIME_MS) || value > i128::from(MAX_TIME_MS) {
                return String::new();
            }
            let ms_total = value as i64;
            let ms = ms_total % 1_000;
            let secs = ms_total / 1_000;
            let second = secs % 60;
            let mins = secs / 60;
            let minute = mins % 60;
            let hour = mins / 60;
            format_time_parts(
                hour,
                minute,
                second,
                ms,
                time_format_for_step(step),
            )
        }
        TemporalKind::DateTimeLocal => {
            if value < i128::from(MIN_DATE_MS) || value > i128::from(MAX_DATE_MS) {
                return String::new();
            }
            let days = value.div_euclid(i128::from(DAY_MS)) as i64;
            let time_ms = value.rem_euclid(i128::from(DAY_MS)) as i64;
            let (year, month, day) = civil_from_days(days);
            if year < 1 || year > 275_760 || month < 1 || month > 12 || day < 1 {
                return String::new();
            }
            if year == 275_760 && (month > 9 || (month == 9 && day > 13)) {
                return String::new();
            }
            if year == 275_760 && month == 9 && day == 13 && time_ms != 0 {
                return String::new();
            }
            let ms = time_ms % 1_000;
            let secs = time_ms / 1_000;
            let second = secs % 60;
            let mins = secs / 60;
            let minute = mins % 60;
            let hour = mins / 60;
            let date = format!("{year:04}-{month:02}-{day:02}");
            if ms != 0 {
                let mut frac = format!("{ms:03}");
                while frac.ends_with('0') {
                    frac.pop();
                }
                format!("{date}T{hour:02}:{minute:02}:{second:02}.{frac}")
            } else if second != 0 {
                format!("{date}T{hour:02}:{minute:02}:{second:02}")
            } else {
                let _ = step;
                format!("{date}T{hour:02}:{minute:02}")
            }
        }
        TemporalKind::Month => {
            if value < i128::from(MIN_MONTHS) || value > i128::from(MAX_MONTHS) {
                return String::new();
            }
            let months = value as i64;
            let month0 = months.rem_euclid(12);
            let year = 1970 + months.div_euclid(12);
            if !(1..=275_760).contains(&year) {
                return String::new();
            }
            if year == 275_760 && month0 > 8 {
                return String::new();
            }
            format!("{year:04}-{:02}", month0 + 1)
        }
        TemporalKind::Week => {
            if value < i128::from(MIN_DATE_MS) || value > i128::from(MAX_DATE_MS) + i128::from(DAY_MS) {
                return String::new();
            }
            let Ok(days) = i64::try_from(value.div_euclid(i128::from(DAY_MS))) else {
                return String::new();
            };
            let (cal_year, _, _) = civil_from_days(days);
            if !(1..=275_760).contains(&cal_year) {
                return String::new();
            }
            let thursday = days + 3 - weekday_mon(days);
            let (iso_year, _, _) = civil_from_days(thursday);
            if !(1..=275_760).contains(&iso_year) {
                return String::new();
            }
            let week = 1 + (thursday - days_from_civil(iso_year, 1, 1)) / 7;
            if !(1..=53).contains(&week) || week > iso_weeks_in_year(iso_year) {
                return String::new();
            }
            if iso_year == 275_760 && week > 37 {
                return String::new();
            }
            format!("{iso_year:04}-W{week:02}")
        }
    }
}

fn segment_field(
    kind: TemporalKind,
    index: usize,
    has_seconds: bool,
    has_ms: bool,
) -> Option<usize> {
    match kind {
        TemporalKind::Date => [F_DAY, F_MONTH, F_YEAR].get(index).copied(),
        TemporalKind::Time => {
            let max_idx = if has_ms {
                3
            } else if has_seconds {
                2
            } else {
                1
            };
            [F_HOUR, F_MINUTE, F_SECOND, F_MS]
                .get(index.min(max_idx))
                .copied()
        }
        TemporalKind::DateTimeLocal => {
            let base = [F_DAY, F_MONTH, F_YEAR, F_HOUR, F_MINUTE, F_SECOND, F_MS];
            let max_idx = if has_ms {
                6
            } else if has_seconds {
                5
            } else {
                4
            };
            base.get(index.min(max_idx)).copied()
        }
        TemporalKind::Month => [F_MONTH, F_YEAR].get(index).copied(),
        TemporalKind::Week => [F_WEEK, F_YEAR].get(index).copied(),
    }
}

fn segment_max_value(field: usize) -> u32 {
    match field {
        F_YEAR => 275_760,
        F_MONTH => 12,
        F_DAY => 31,
        F_HOUR => 23,
        F_MINUTE | F_SECOND => 59,
        F_WEEK => 53,
        F_MS => 999,
        _ => 0,
    }
}

fn segment_min_value(field: usize) -> u32 {
    match field {
        F_YEAR | F_MONTH | F_DAY | F_WEEK => 1,
        F_HOUR | F_MINUTE | F_SECOND => 0,
        _ => 0,
    }
}

struct TemporalDisplayBuilder {
    text: String,
    ranges: [Option<Range<usize>>; 8],
}

impl TemporalDisplayBuilder {
    fn new() -> Self {
        Self {
            text: String::new(),
            ranges: std::array::from_fn(|_| None),
        }
    }

    fn literal(&mut self, text: &str) {
        self.text.push_str(text);
    }

    fn field(&mut self, field: usize, value: u32, placeholder: &str) {
        let rendered = if value == SEGMENT_NONE {
            placeholder.to_owned()
        } else if field == F_YEAR {
            format!("{value:04}")
        } else if field == F_MS {
            format!("{value:03}")
        } else {
            format!("{value:02}")
        };
        let start = self.text.len();
        self.text.push_str(&rendered);
        self.ranges[field] = Some(start..self.text.len());
    }
}

/// Splits an ASCII canonical temporal value on `separator`, returning byte
/// ranges for each part (keeping offsets relative to the input slice).
fn split_temporal_parts(s: &str, separator: char) -> Vec<Range<usize>> {
    let mut parts = Vec::new();
    let mut start = 0;
    for (index, ch) in s.char_indices() {
        if ch == separator {
            parts.push(start..index);
            start = index + ch.len_utf8();
        }
    }
    parts.push(start..s.len());
    parts
}

fn fill_time_part_ranges(
    ranges: &mut [Option<Range<usize>>; 8],
    time: &str,
    base: usize,
) {
    let (whole, fraction) = match time.find('.') {
        Some(index) => (&time[..index], Some(index)),
        None => (time, None),
    };
    let parts = split_temporal_parts(whole, ':');
    if let Some(part) = parts.first() {
        ranges[F_HOUR] = Some(base + part.start..base + part.end);
    }
    if let Some(part) = parts.get(1) {
        ranges[F_MINUTE] = Some(base + part.start..base + part.end);
    }
    if let Some(part) = parts.get(2) {
        ranges[F_SECOND] = Some(base + part.start..base + part.end);
    }
    if let Some(dot) = fraction
        && dot + 1 < time.len()
    {
        ranges[F_MS] = Some(base + dot + 1..base + time.len());
    }
}

impl ElementData {
    /// Sanitized `max` IDL value for `<progress>` (default 1, only > 0).
    pub fn progress_max(&self) -> f64 {
        parse_html_f64(self.get_attr("max"))
            .filter(|&v| v > 0.0)
            .unwrap_or(1.0)
    }

    /// `<progress>` is indeterminate only when the `value` attribute is absent.
    pub fn is_indeterminate_progress(&self) -> bool {
        self.tag_name == "progress" && self.get_attr("value").is_none()
    }

    /// Sanitized `value` IDL value for `<progress>`: missing/invalid/negative
    /// values are 0 and values above `max` clamp to `max`.
    pub fn progress_value(&self) -> f64 {
        match self.get_attr("value") {
            None => 0.0,
            Some(raw) => {
                let parsed = parse_html_f64(Some(raw)).unwrap_or(0.0);
                parsed.max(0.0).min(self.progress_max())
            }
        }
    }

    /// `position` IDL value for `<progress>`: -1 without a `value` attribute.
    pub fn progress_position(&self) -> f64 {
        match self.get_attr("value") {
            None => -1.0,
            Some(_) => self.progress_value() / self.progress_max(),
        }
    }

    /// Sanitized `<meter>` parameters matching Chrome 159 getters.
    pub fn meter_spec(&self) -> MeterSpec {
        let min = parse_html_f64(self.get_attr("min")).unwrap_or(0.0);
        let mut max = parse_html_f64(self.get_attr("max")).unwrap_or(1.0);
        if max < min {
            max = min;
        }
        let low = parse_html_f64(self.get_attr("low"))
            .unwrap_or(min)
            .clamp(min, max);
        let mut high = parse_html_f64(self.get_attr("high"))
            .unwrap_or(max)
            .clamp(min, max);
        if high < low {
            high = low;
        }
        let midpoint = min * 0.5 + max * 0.5;
        let optimum = parse_html_f64(self.get_attr("optimum"))
            .unwrap_or(midpoint)
            .clamp(min, max);
        // HTML meter algorithm: a missing or unparseable `value` defaults to
        // zero before clamping into [min, max] (Chrome 159: `min=-1 max=1`
        // reports value 0 and paints half-filled, not an empty gauge).
        let value = parse_html_f64(self.get_attr("value"))
            .unwrap_or(0.0)
            .clamp(min, max);
        MeterSpec {
            min,
            max,
            low,
            high,
            optimum,
            value,
        }
    }

    pub fn is_range_control(&self) -> bool {
        self.tag_name == "input"
            && self
                .get_attr("type")
                .is_some_and(|t| t.eq_ignore_ascii_case("range"))
    }

    pub fn range_spec(&self) -> RangeSpec {
        let min_attr = self.get_attr("min");
        let max_attr = self.get_attr("max");
        let step_attr = self.get_attr("step");
        let value_attr = self.get_attr("value");
        let parsed_min = parse_finite_f64(min_attr);
        let min = parsed_min.unwrap_or(0.0);
        let raw_max = parse_finite_f64(max_attr).unwrap_or(100.0);
        let max = if raw_max < min { min } else { raw_max };
        let step_base = parsed_min
            .or_else(|| parse_finite_f64(value_attr))
            .unwrap_or(0.0);
        let step = if step_attr.is_some_and(|s| s.trim().eq_ignore_ascii_case("any")) {
            None
        } else {
            Some(parse_finite_f64(step_attr).filter(|&s| s > 0.0).unwrap_or(1.0))
        };
        let valid_step_attr = step_attr.filter(|&s| parse_finite_f64(Some(s)).is_some_and(|v| v > 0.0));
        let base_attr = if parsed_min.is_some() {
            min_attr
        } else {
            value_attr.filter(|&s| parse_finite_f64(Some(s)).is_some())
        };
        let step_decimals = decimal_places(base_attr).max(decimal_places(valid_step_attr));
        RangeSpec {
            min,
            max,
            step_base,
            step,
            step_decimals,
        }
    }

    pub fn range_value(&self) -> f64 {
        let spec = self.range_spec();
        if let Some(v) = parse_finite_f64(Some(&self.input_value)) {
            spec.sanitize(v)
        } else {
            spec.default_value()
        }
    }

    pub fn range_value_string(&self) -> String {
        let spec = self.range_spec();
        spec.format(self.range_value())
    }

    /// Applies HTML range value sanitization directly to stored `input_value`
    /// whenever constraints (`min`/`max`/`step`/`type`/`value`) change.
    pub fn sanitize_range_value(&mut self) {
        if self.is_range_control() {
            let sanitized = self.range_value_string();
            if self.input_value != sanitized {
                self.input_value = sanitized;
                self.selection = None;
            }
        }
    }

    pub fn input_kind(&self) -> InputKind {
        if self.tag_name != "input" {
            return InputKind::Other;
        }
        match self
            .get_attr("type")
            .unwrap_or("text")
            .to_ascii_lowercase()
            .as_str()
        {
            "number" => InputKind::Number,
            "range" => InputKind::Range,
            "date" => InputKind::Temporal(TemporalKind::Date),
            "time" => InputKind::Temporal(TemporalKind::Time),
            "datetime-local" => InputKind::Temporal(TemporalKind::DateTimeLocal),
            "month" => InputKind::Temporal(TemporalKind::Month),
            "week" => InputKind::Temporal(TemporalKind::Week),
            _ => InputKind::Other,
        }
    }

    pub fn temporal_type(&self) -> Option<TemporalKind> {
        match self.input_kind() {
            InputKind::Temporal(kind) => Some(kind),
            _ => None,
        }
    }

    pub fn is_number_control(&self) -> bool {
        matches!(self.input_kind(), InputKind::Number)
    }

    pub fn is_temporal_control(&self) -> bool {
        matches!(self.input_kind(), InputKind::Temporal(_))
    }

    /// Sanitizes a proposed value string according to the current input type.
    pub fn sanitize_proposed_value(&self, proposed: &str) -> String {
        match self.input_kind() {
            InputKind::Number => sanitize_number_value(proposed),
            InputKind::Temporal(kind) => sanitize_temporal_value(kind, proposed),
            _ => proposed.to_owned(),
        }
    }

    pub fn clear_edit_state(&mut self) {
        self.bad_input = false;
        self.input_segment = 0;
        self.input_buffer.clear();
        self.segment_fields = [SEGMENT_NONE; 8];
    }

    /// Number/temporal value sanitization at parse/set/type-change time.
    pub fn sanitize_typed_value(&mut self) {
        if matches!(
            self.input_kind(),
            InputKind::Number | InputKind::Temporal(_)
        ) {
            let sanitized = self.sanitize_proposed_value(&self.input_value);
            if sanitized != self.input_value {
                self.input_value = sanitized;
                self.selection = None;
            }
        }
        self.clear_edit_state();
    }

    /// Before sanitizing a type change, normalize an edited number buffer to
    /// the value Chrome exposes to the new type (`value` getter): an invalid
    /// unfinished buffer becomes empty, and a trailing decimal separator is
    /// dropped. Temporal edit buffers are already normalized in `input_value`.
    pub fn normalize_type_change(&mut self, old_kind: InputKind) {
        if old_kind == InputKind::Number && self.input_kind() != InputKind::Number {
            let normalized = if self.bad_input {
                String::new()
            } else {
                number_idl_source(&self.input_value).to_owned()
            };
            self.input_value = normalized;
            self.bad_input = false;
            self.selection = None;
        }
    }

    /// Unconditional sanitization according to the current type (used by form reset).
    pub fn sanitize_input_value(&mut self) {
        match self.input_kind() {
            InputKind::Range => self.sanitize_range_value(),
            InputKind::Number | InputKind::Temporal(_) => self.sanitize_typed_value(),
            InputKind::Other => {}
        }
    }

    /// Paste / non-keyboard user edit cleanup for typed inputs.
    pub fn sanitize_after_paste(&mut self) {
        if matches!(
            self.input_kind(),
            InputKind::Number | InputKind::Temporal(_)
        ) {
            let sanitized = self.sanitize_proposed_value(&self.input_value);
            if sanitized != self.input_value {
                self.input_value = sanitized;
                self.selection = None;
            }
            self.clear_edit_state();
        }
    }

    fn number_spec(&self) -> NumberSpec {
        let min_attr = self.get_attr("min");
        let max_attr = self.get_attr("max");
        let value_attr = self.get_attr("value");
        let step_attr = self.get_attr("step");
        let min = min_attr.as_deref().and_then(parse_valid_number);
        let max = max_attr.as_deref().and_then(parse_valid_number);
        let is_any = step_attr
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("any"));
        let valid_step_attr = step_attr
            .as_deref()
            .filter(|s| parse_valid_number(*s).is_some_and(|v| v > 0.0));
        let step = if is_any {
            None
        } else {
            Some(
                valid_step_attr
                    .and_then(parse_valid_number)
                    .unwrap_or(1.0),
            )
        };
        let step_base = min
            .or_else(|| value_attr.as_deref().and_then(parse_valid_number))
            .unwrap_or(0.0);
        NumberSpec {
            min,
            max,
            step,
            step_base,
        }
    }

    fn number_decimal_spec(&self) -> NumberDecimalSpec {
        let min_attr = self.get_attr("min").and_then(|s| Decimal::parse(&s));
        let max_attr = self.get_attr("max").and_then(|s| Decimal::parse(&s));
        let value_attr = self.get_attr("value").and_then(|s| Decimal::parse(&s));
        let step_attr = self.get_attr("step");
        let step_any = step_attr
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("any"));
        let step = if step_any {
            Decimal::one()
        } else {
            step_attr
                .as_deref()
                .and_then(Decimal::parse)
                .filter(|d| d.is_positive())
                .unwrap_or_else(Decimal::one)
        };
        let double_max = Decimal::double_max();
        let min = min_attr.unwrap_or_else(|| double_max.negate());
        let max = max_attr.unwrap_or(double_max);
        let step_base = min_attr.or(value_attr).unwrap_or_else(Decimal::zero);
        NumberDecimalSpec {
            min,
            max,
            step,
            step_base,
        }
    }

    fn temporal_step_spec(&self, kind: TemporalKind) -> TemporalSpec {
        let min_attr = self.get_attr("min");
        let max_attr = self.get_attr("max");
        let value_attr = self.get_attr("value");
        let step_attr = self.get_attr("step");
        let parsed_min = min_attr
            .as_deref()
            .and_then(|s| temporal_parse_numeric(kind, s));
        let parsed_max = max_attr
            .as_deref()
            .and_then(|s| temporal_parse_numeric(kind, s));
        let (default_min, default_max) = temporal_default_bounds(kind);
        let min = parsed_min.unwrap_or(default_min);
        let max = parsed_max.unwrap_or(default_max);
        let step_base = parsed_min
            .or_else(|| {
                value_attr
                    .as_deref()
                    .and_then(|s| temporal_parse_numeric(kind, s))
            })
            .unwrap_or_else(|| temporal_default_base(kind));
        let step_any = step_attr
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("any"));
        let parsed_step = step_attr
            .as_deref()
            .and_then(parse_valid_number)
            .filter(|v| *v > 0.0);
        let step = if step_any {
            None
        } else {
            Some(match kind {
                TemporalKind::Date => {
                    let days = parsed_step.unwrap_or(1.0).round();
                    if !days.is_finite()
                        || days >= (OVERSIZED_TEMPORAL_STEP / i128::from(DAY_MS)) as f64
                    {
                        OVERSIZED_TEMPORAL_STEP
                    } else {
                        (days as i128).max(1) * i128::from(DAY_MS)
                    }
                }
                TemporalKind::Week => {
                    let week_ms = 7 * i128::from(DAY_MS);
                    let weeks = parsed_step.unwrap_or(1.0).round();
                    if !weeks.is_finite() || weeks >= (OVERSIZED_TEMPORAL_STEP / week_ms) as f64 {
                        OVERSIZED_TEMPORAL_STEP
                    } else {
                        (weeks as i128).max(1) * week_ms
                    }
                }
                TemporalKind::Month => {
                    let months = parsed_step.unwrap_or(1.0).round();
                    if !months.is_finite() || months >= OVERSIZED_TEMPORAL_STEP as f64 {
                        OVERSIZED_TEMPORAL_STEP
                    } else {
                        (months as i128).max(1)
                    }
                }
                TemporalKind::Time | TemporalKind::DateTimeLocal => {
                    let ms = (parsed_step.unwrap_or(60.0) * 1000.0).round();
                    if !ms.is_finite() || ms >= OVERSIZED_TEMPORAL_STEP as f64 {
                        OVERSIZED_TEMPORAL_STEP
                    } else {
                        (ms as i128).max(1)
                    }
                }
            })
        };
        TemporalSpec {
            min,
            max,
            step,
            step_base,
        }
    }

    /// Effective (min, max) bounds in the type's numeric units for validity.
    pub fn numeric_bounds(&self) -> Option<(f64, f64)> {
        match self.input_kind() {
            InputKind::Number => {
                let spec = self.number_spec();
                Some((spec.min.unwrap_or(-f64::MAX), spec.max.unwrap_or(f64::MAX)))
            }
            InputKind::Temporal(kind) => {
                let spec = self.temporal_step_spec(kind);
                Some((spec.min as f64, spec.max as f64))
            }
            _ => None,
        }
    }

    /// Converts a value string to the type's numeric units (used by validity).
    pub fn parse_numeric_value(&self, text: &str) -> Option<f64> {
        match self.input_kind() {
            InputKind::Number => parse_valid_number(text),
            InputKind::Temporal(kind) => temporal_parse_numeric(kind, text).map(|v| v as f64),
            _ => None,
        }
    }

    /// `value` getter for `<input type=number>`, matching Chrome's handling of
    /// empty/invalid buffers and a trailing typed decimal separator.
    pub fn number_idl_value(&self) -> String {
        if self.bad_input {
            return String::new();
        }
        number_idl_source(&self.input_value).to_owned()
    }

    /// `valueAsNumber` getter value (NaN when empty, invalid or not applicable).
    pub fn value_as_number(&self) -> f64 {
        match self.input_kind() {
            InputKind::Range => self.range_value(),
            InputKind::Number => {
                if self.bad_input {
                    return f64::NAN;
                }
                parse_valid_number(number_idl_source(&self.input_value)).unwrap_or(f64::NAN)
            }
            InputKind::Temporal(kind) => {
                temporal_parse_numeric(kind, &self.input_value).map_or(f64::NAN, |v| v as f64)
            }
            InputKind::Other => f64::NAN,
        }
    }

    /// `valueAsDate` getter value as UTC milliseconds (date/time/month/week only).
    pub fn value_as_date_ms(&self) -> Option<f64> {
        match self.input_kind() {
            InputKind::Temporal(TemporalKind::Date) => parse_date_string(&self.input_value)
                .map(|(y, m, d)| (days_from_civil(y, m, d) * DAY_MS) as f64),
            InputKind::Temporal(TemporalKind::Time) => {
                temporal_parse_numeric(TemporalKind::Time, &self.input_value).map(|v| v as f64)
            }
            InputKind::Temporal(TemporalKind::Month) => parse_month_string(&self.input_value)
                .map(|(y, m)| (days_from_civil(y, m, 1) * DAY_MS) as f64),
            InputKind::Temporal(TemporalKind::Week) => parse_week_string(&self.input_value)
                .and_then(|(y, w)| iso_week_start_days(y, w))
                .map(|days| (days * DAY_MS) as f64),
            _ => None,
        }
    }

    pub fn numeric_step_mismatch(&self, value: f64) -> bool {
        if !value.is_finite() {
            return false;
        }
        match self.input_kind() {
            InputKind::Number => {
                let spec = self.number_spec();
                let Some(step) = spec.step else {
                    return false;
                };
                number_step_mismatch_raw(value, spec.step_base, step)
            }
            InputKind::Temporal(kind) => {
                self.temporal_step_spec(kind).step_mismatch(value.round() as i128)
            }
            _ => false,
        }
    }

    /// Exact step-mismatch check backed by Blink-style 18-digit `Decimal`
    /// arithmetic for `<input type=number>` so values such as
    /// `4503599627370496.5` (which round to an integer in `f64`) still match
    /// Chrome 159.
    pub fn numeric_step_mismatch_str(&self, text: &str) -> bool {
        if matches!(self.input_kind(), InputKind::Number) {
            if self
                .get_attr("step")
                .is_some_and(|s| s.eq_ignore_ascii_case("any"))
            {
                return false;
            }
            if let Some(d) = Decimal::parse(text) {
                return self.number_decimal_spec().step_mismatch(d);
            }
        }
        self.parse_numeric_value(text)
            .is_some_and(|v| self.numeric_step_mismatch(v))
    }

    pub fn set_value_as_number(&mut self, n: f64) -> bool {
        let kind = self.input_kind();
        let text = match kind {
            InputKind::Number => {
                if n.is_nan() {
                    String::new()
                } else {
                    format_js_number(n)
                }
            }
            InputKind::Temporal(TemporalKind::Date) => {
                if n.is_nan() {
                    String::new()
                } else {
                    let rounded = n.round();
                    if !rounded.is_finite() || rounded < -8.64e15 || rounded > 8.64e15 {
                        String::new()
                    } else {
                        temporal_serialize(TemporalKind::Date, rounded as i128, None)
                    }
                }
            }
            InputKind::Temporal(TemporalKind::Time) => {
                if n.is_nan() {
                    String::new()
                } else {
                    let spec = self.temporal_step_spec(TemporalKind::Time);
                    let ms = n.rem_euclid(86_400_000.0).floor() as i64;
                    temporal_serialize(TemporalKind::Time, i128::from(ms), spec.step)
                }
            }
            InputKind::Temporal(TemporalKind::DateTimeLocal) => {
                if n.is_nan() {
                    String::new()
                } else {
                    let spec = self.temporal_step_spec(TemporalKind::DateTimeLocal);
                    let rounded = n.round();
                    if !rounded.is_finite() || rounded < -8.64e15 || rounded > 8.64e15 {
                        String::new()
                    } else {
                        temporal_serialize(TemporalKind::DateTimeLocal, rounded as i128, spec.step)
                    }
                }
            }
            InputKind::Temporal(TemporalKind::Month) => {
                if n.is_nan() {
                    String::new()
                } else {
                    let rounded = n.round();
                    if !rounded.is_finite()
                        || rounded < MIN_MONTHS as f64
                        || rounded > MAX_MONTHS as f64
                    {
                        String::new()
                    } else {
                        temporal_serialize(TemporalKind::Month, rounded as i128, None)
                    }
                }
            }
            InputKind::Temporal(TemporalKind::Week) => {
                if n.is_nan() {
                    String::new()
                } else {
                    let rounded = n.round();
                    if !rounded.is_finite() || rounded.abs() > 9.0e18 {
                        String::new()
                    } else {
                        temporal_serialize(TemporalKind::Week, rounded as i128, None)
                    }
                }
            }
            _ => return false,
        };
        self.assign_value(text);
        true
    }

    pub fn set_value_as_date_ms(&mut self, ms: Option<f64>) -> bool {
        let Some(kind) = self.temporal_type() else {
            return false;
        };
        if kind == TemporalKind::DateTimeLocal {
            return false;
        }
        let text = match (kind, ms) {
            (_, None) => String::new(),
            (TemporalKind::Date, Some(v)) => {
                if !v.is_finite() {
                    String::new()
                } else {
                    let rounded = v.round();
                    if rounded < -8.64e15 || rounded > 8.64e15 {
                        String::new()
                    } else {
                        temporal_serialize(TemporalKind::Date, rounded as i128, None)
                    }
                }
            }
            (TemporalKind::Time, Some(v)) => {
                if !v.is_finite() {
                    String::new()
                } else {
                    let spec = self.temporal_step_spec(TemporalKind::Time);
                    let ms = v.rem_euclid(86_400_000.0).floor() as i64;
                    temporal_serialize(TemporalKind::Time, i128::from(ms), spec.step)
                }
            }
            (TemporalKind::Month, Some(v)) => {
                if !v.is_finite() {
                    String::new()
                } else {
                    let rounded = v.round();
                    if rounded < -8.64e15 || rounded > 8.64e15 {
                        String::new()
                    } else {
                        let days =
                            (rounded as i128).div_euclid(i128::from(DAY_MS)) as i64;
                        let (y, m, _) = civil_from_days(days);
                        if !(1..=275_760).contains(&y) || (y == 275_760 && m > 9) {
                            String::new()
                        } else {
                            let months = (i128::from(y) - 1970) * 12 + i128::from(m - 1);
                            temporal_serialize(TemporalKind::Month, months, None)
                        }
                    }
                }
            }
            (TemporalKind::Week, Some(v)) => {
                if !v.is_finite() {
                    String::new()
                } else {
                    let rounded = v.round();
                    if rounded.abs() > 9.0e18 {
                        String::new()
                    } else {
                        temporal_serialize(TemporalKind::Week, rounded as i128, None)
                    }
                }
            }
            _ => String::new(),
        };
        self.assign_value(text);
        true
    }

    fn number_step_apply(&self, n: i64, from_layout: bool) -> Result<Option<String>, StepError> {
        let step_any_attr = self
            .get_attr("step")
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("any"));
        if step_any_attr && !from_layout {
            return Err(StepError::NoStep);
        }
        let spec = self.number_decimal_spec();
        if spec.min > spec.max {
            return Ok(None);
        }
        let Some(aligned_max) = spec.snapped_maximum() else {
            return Ok(None);
        };
        let parsed = if self.bad_input {
            None
        } else {
            Decimal::parse(number_idl_source(&self.input_value))
        };
        let current_was_invalid = parsed.is_none();
        let current = parsed.unwrap_or_else(Decimal::zero);
        let step = spec.step;
        let mut new_value = current;
        let mut count = n;
        if !step_any_attr && spec.step_mismatch(current) {
            if count < 0 {
                let units = new_value.sub(spec.step_base).div(step).floor();
                new_value = spec.step_base.add(units.mul(step));
                count += 1;
            } else if count > 0 {
                let units = new_value.sub(spec.step_base).div(step).ceil();
                new_value = spec.step_base.add(units.mul(step));
                count -= 1;
            }
        }
        new_value = new_value.add(step.mul(Decimal::from_i64(count)));
        let ten_power_of_21 = Decimal {
            negative: false,
            exponent: 21,
            coefficient: 1,
        };
        if !step_any_attr && new_value < ten_power_of_21 && !spec.step_mismatch(current) {
            new_value = spec.round_by_step(new_value);
        }
        if new_value < spec.min {
            let units = spec.min.sub(spec.step_base).div(step).ceil();
            new_value = spec.step_base.add(units.mul(step));
        }
        if new_value > spec.max {
            new_value = aligned_max;
        }
        if !current_was_invalid
            && ((count < 0 && current < new_value) || (count > 0 && current > new_value))
        {
            return Ok(None);
        }
        Ok(Some(new_value.serialize()))
    }

    fn temporal_step_apply(&self, kind: TemporalKind, n: i64) -> Result<Option<String>, StepError> {
        let spec = self.temporal_step_spec(kind);
        let Some(step) = spec.step else {
            return Err(StepError::NoStep);
        };
        if spec.min > spec.max {
            return Ok(None);
        }
        let mut aligned_max =
            spec.step_base + floor_div_i128(spec.max - spec.step_base, step) * step;
        if aligned_max > spec.max {
            aligned_max -= step;
        }
        if aligned_max < spec.min {
            return Ok(None);
        }
        let parsed = if self.bad_input {
            None
        } else {
            temporal_parse_numeric(kind, &self.input_value)
        };
        let current_was_invalid = parsed.is_none();
        let current = parsed.unwrap_or(0);
        let base = spec.step_base;
        let current_mismatch = spec.step_mismatch(current);
        let mut new_value = current;
        let mut count = i128::from(n);
        if current_mismatch {
            if count < 0 {
                new_value = base + floor_div_i128(new_value - base, step) * step;
                count += 1;
            } else if count > 0 {
                new_value = base + ceil_div_i128(new_value - base, step) * step;
                count -= 1;
            }
        }
        new_value = new_value.saturating_add(step.saturating_mul(count));
        if !current_mismatch && new_value >= spec.min && new_value <= spec.max {
            new_value = base + round_div_i128(new_value - base, step) * step;
        }
        if new_value < spec.min {
            new_value = base + ceil_div_i128(spec.min - base, step) * step;
        }
        if new_value > spec.max {
            new_value = aligned_max;
        }
        if !current_was_invalid
            && ((count < 0 && current < new_value) || (count > 0 && current > new_value))
        {
            return Ok(None);
        }
        Ok(Some(temporal_serialize(kind, new_value, Some(step))))
    }

    /// Applies Stepping for number/date/time types. `from_layout` is the
    /// keyboard-arrow path where `step="any"` falls back to the default step.
    pub fn step_input_value(&mut self, n: i64, from_layout: bool) -> Result<bool, StepError> {
        let old_value = self.input_value.clone();
        let old_bad = self.bad_input;
        let result = match self.input_kind() {
            InputKind::Number => self.number_step_apply(n, from_layout),
            InputKind::Temporal(kind) => self.temporal_step_apply(kind, n),
            InputKind::Range | InputKind::Other => return Err(StepError::NotSteppable),
        };
        if let Some(value) = result? {
            self.assign_value(value);
        }
        Ok(self.input_value != old_value || (old_bad && !self.bad_input))
    }

    /// User-typed character for `<input type=number>`.
    /// `decimal_comma` selects the locale decimal separator (`,` vs `.`); the
    /// other separator is ignored, like Chrome's locale-aware number filter.
    /// The character replaces the current selection or is inserted at the
    /// caret, matching Chrome 159's selection-aware number editor.
    pub fn number_insert_char(&mut self, ch: char, decimal_comma: bool) -> bool {
        if !number_typing_char(ch, decimal_comma) {
            return false;
        }
        let normalized = match ch {
            ',' | '.' => '.',
            c => c,
        };
        let range = self.selection_range();
        let mut raw = self.input_value.clone();
        raw.replace_range(range.clone(), "");
        let mut pos = range.start;
        match normalized {
            'e' | 'E' => {
                if raw.contains(['e', 'E']) || raw[pos..].contains('.') {
                    return false;
                }
            }
            '.' => {
                if raw.contains('.') || raw[..pos].contains(['e', 'E']) {
                    return false;
                }
            }
            _ => {}
        }
        if normalized.is_ascii_digit() && raw == "+" {
            raw.clear();
            pos = 0;
        }
        raw.insert(pos, normalized);
        pos += normalized.len_utf8();
        self.input_value = raw;
        self.refresh_number_bad_input();
        self.dirty_value = true;
        self.user_edited = true;
        self.selection = Some((pos, pos));
        true
    }

    fn refresh_number_bad_input(&mut self) {
        self.bad_input = !number_buffer_valid(&self.input_value);
    }

    fn number_delete_range(&mut self, backwards: bool) -> bool {
        let range = self.selection_range();
        let (start, end, caret) = if !range.is_empty() {
            (range.start, range.end, range.start)
        } else if backwards {
            if range.start == 0 {
                return false;
            }
            let start = self.input_value[..range.start]
                .char_indices()
                .next_back()
                .map_or(0, |(index, _)| index);
            (start, range.start, start)
        } else {
            if range.start >= self.input_value.len() {
                return false;
            }
            let end = self.input_value[range.start..]
                .char_indices()
                .nth(1)
                .map_or(self.input_value.len(), |(index, _)| range.start + index);
            (range.start, end, range.start)
        };
        self.input_value.replace_range(start..end, "");
        self.refresh_number_bad_input();
        self.dirty_value = true;
        self.user_edited = true;
        self.selection = Some((caret, caret));
        true
    }

    /// Backspace in `<input type=number>`: removes the selection, or the
    /// character before the caret (Chrome 159 caret-aware number editing).
    pub fn number_backspace(&mut self) -> bool {
        self.number_delete_range(true)
    }

    /// Delete in `<input type=number>`: removes the selection, or the
    /// character after the caret.
    pub fn number_delete(&mut self) -> bool {
        self.number_delete_range(false)
    }

    /// Visible text and active segment byte range for a temporal input.
    /// Incomplete date/time edits keep an empty IDL `value`, so the renderer
    /// uses this separate segment view to paint the retained fields and the
    /// active segment instead of rendering a blank control.
    fn temporal_display_for_value(&self, kind: TemporalKind) -> TemporalDisplayBuilder {
        let mut builder = TemporalDisplayBuilder::new();
        if let Some(fields) = self.temporal_fields_from_value(kind) {
            self.append_temporal_display_fields(kind, &fields, &mut builder);
            return builder;
        }
        builder.text = self.input_value.clone();
        if let Some(ranges) = self.temporal_value_ranges(kind) {
            builder.ranges = ranges;
        }
        builder
    }

    pub fn temporal_display(&self, focused: bool) -> Option<(String, Option<Range<usize>>)> {
        let kind = self.temporal_type()?;
        let has_segments = self
            .segment_fields
            .iter()
            .any(|&value| value != SEGMENT_NONE);
        if !self.input_value.is_empty() {
            let builder = self.temporal_display_for_value(kind);
            if !focused && builder.text == self.input_value {
                return None;
            }
            let active = self
                .active_temporal_field(kind)
                .and_then(|field| builder.ranges[field].clone());
            return Some((builder.text, active));
        }
        if !has_segments && !focused {
            return None;
        }
        let mut builder = TemporalDisplayBuilder::new();
        self.append_temporal_display_fields(kind, &self.segment_fields, &mut builder);
        let active = self
            .active_temporal_field(kind)
            .and_then(|field| builder.ranges[field].clone());
        Some((builder.text, active))
    }

    fn append_temporal_display_fields(
        &self,
        kind: TemporalKind,
        fields: &[u32; 8],
        builder: &mut TemporalDisplayBuilder,
    ) {
        match kind {
            TemporalKind::Date => Self::append_date_display_fields(fields, builder),
            TemporalKind::Time => self.append_time_display_fields(kind, fields, builder),
            TemporalKind::DateTimeLocal => {
                Self::append_date_display_fields(fields, builder);
                builder.literal("T");
                self.append_time_display_fields(kind, fields, builder);
            }
            TemporalKind::Month => {
                builder.field(F_YEAR, fields[F_YEAR], "yyyy");
                builder.literal("-");
                builder.field(F_MONTH, fields[F_MONTH], "mm");
            }
            TemporalKind::Week => {
                builder.field(F_YEAR, fields[F_YEAR], "yyyy");
                builder.literal("-W");
                builder.field(F_WEEK, fields[F_WEEK], "ww");
            }
        }
    }

    /// Maps a byte offset inside the rendered temporal display string to the
    /// closest editable segment and resets the partial digit buffer.
    pub fn select_temporal_segment_at_display_offset(
        &mut self,
        offset: usize,
        focused: bool,
    ) -> bool {
        let Some(kind) = self.temporal_type() else {
            return false;
        };
        let has_segments = self
            .segment_fields
            .iter()
            .any(|&value| value != SEGMENT_NONE);
        let ranges = if !self.input_value.is_empty() {
            Some(self.temporal_display_for_value(kind).ranges)
        } else if has_segments || focused {
            let mut builder = TemporalDisplayBuilder::new();
            self.append_temporal_display_fields(kind, &self.segment_fields, &mut builder);
            Some(builder.ranges)
        } else {
            None
        };
        let Some(ranges) = ranges else {
            self.input_segment = 0;
            self.input_buffer.clear();
            return true;
        };
        let count = self.temporal_segment_count();
        let mut best_seg = 0usize;
        let mut best_dist = usize::MAX;
        for seg in 0..count {
            let Some(field) = self.temporal_field_at(kind, seg) else {
                continue;
            };
            let Some(r) = &ranges[field] else {
                continue;
            };
            let dist = if offset < r.start {
                r.start - offset
            } else if offset > r.end {
                offset - r.end
            } else {
                0
            };
            if dist < best_dist {
                best_dist = dist;
                best_seg = seg;
            }
        }
        self.input_segment = best_seg as u8;
        self.input_buffer.clear();
        true
    }

    fn active_temporal_field(&self, kind: TemporalKind) -> Option<usize> {
        let count = self.temporal_segment_count().max(1);
        let segment = (self.input_segment as usize).min(count - 1);
        self.temporal_field_at(kind, segment)
    }

    fn append_date_display_fields(fields: &[u32; 8], builder: &mut TemporalDisplayBuilder) {
        builder.field(F_YEAR, fields[F_YEAR], "yyyy");
        builder.literal("-");
        builder.field(F_MONTH, fields[F_MONTH], "mm");
        builder.literal("-");
        builder.field(F_DAY, fields[F_DAY], "dd");
    }

    fn temporal_min_precision_base(&self, kind: TemporalKind) -> Option<i128> {
        self.get_attr("min")
            .and_then(|s| temporal_parse_numeric(kind, s))
    }

    fn temporal_has_milliseconds(&self, kind: TemporalKind) -> bool {
        let parsed_has_ms = match kind {
            TemporalKind::Time => parse_time_parts(&self.input_value).is_some_and(|t| t.has_ms),
            TemporalKind::DateTimeLocal => parse_datetime_local_parts(&self.input_value)
                .is_some_and(|(_, _, _, t)| t.has_ms),
            _ => false,
        };
        matches!(kind, TemporalKind::Time | TemporalKind::DateTimeLocal)
            && (parsed_has_ms
                || self.segment_fields[F_MS] != SEGMENT_NONE
                || matches!(self.temporal_step_spec(kind).step, Some(ms) if ms % 1_000 != 0)
                || self
                    .temporal_min_precision_base(kind)
                    .is_some_and(|base| base % 1_000 != 0))
    }

    fn append_time_display_fields(
        &self,
        kind: TemporalKind,
        fields: &[u32; 8],
        builder: &mut TemporalDisplayBuilder,
    ) {
        builder.field(F_HOUR, fields[F_HOUR], "hh");
        builder.literal(":");
        builder.field(F_MINUTE, fields[F_MINUTE], "mm");
        if self.temporal_has_seconds(kind) {
            builder.literal(":");
            builder.field(F_SECOND, fields[F_SECOND], "ss");
            if self.temporal_has_milliseconds(kind) {
                builder.literal(".");
                builder.field(F_MS, fields[F_MS], "sss");
            }
        }
    }

    fn temporal_value_ranges(&self, kind: TemporalKind) -> Option<[Option<Range<usize>>; 8]> {
        let mut ranges: [Option<Range<usize>>; 8] = std::array::from_fn(|_| None);
        let value = self.input_value.as_str();
        match kind {
            TemporalKind::Date => {
                let parts = split_temporal_parts(value, '-');
                if let Some(part) = parts.first() {
                    ranges[F_YEAR] = Some(part.clone());
                }
                if let Some(part) = parts.get(1) {
                    ranges[F_MONTH] = Some(part.clone());
                }
                if let Some(part) = parts.get(2) {
                    ranges[F_DAY] = Some(part.clone());
                }
            }
            TemporalKind::Time => fill_time_part_ranges(&mut ranges, value, 0),
            TemporalKind::DateTimeLocal => {
                let split = value.find('T').or_else(|| value.find(' '))?;
                let date_parts = split_temporal_parts(&value[..split], '-');
                if let Some(part) = date_parts.first() {
                    ranges[F_YEAR] = Some(part.clone());
                }
                if let Some(part) = date_parts.get(1) {
                    ranges[F_MONTH] = Some(part.clone());
                }
                if let Some(part) = date_parts.get(2) {
                    ranges[F_DAY] = Some(part.clone());
                }
                fill_time_part_ranges(&mut ranges, &value[split + 1..], split + 1);
            }
            TemporalKind::Month => {
                let parts = split_temporal_parts(value, '-');
                if let Some(part) = parts.first() {
                    ranges[F_YEAR] = Some(part.clone());
                }
                if let Some(part) = parts.get(1) {
                    ranges[F_MONTH] = Some(part.clone());
                }
            }
            TemporalKind::Week => {
                let split = value.find("-W")?;
                ranges[F_YEAR] = Some(0..split);
                ranges[F_WEEK] = Some(split + 2..value.len());
            }
        }
        Some(ranges)
    }

    fn temporal_has_seconds(&self, kind: TemporalKind) -> bool {
        match kind {
            TemporalKind::Time | TemporalKind::DateTimeLocal => {
                let parsed_has = match kind {
                    TemporalKind::Time => {
                        parse_time_parts(&self.input_value).is_some_and(|t| t.has_second)
                    }
                    _ => parse_datetime_local_parts(&self.input_value)
                        .is_some_and(|(_, _, _, t)| t.has_second),
                };
                if parsed_has
                    || self.segment_fields[F_SECOND] != SEGMENT_NONE
                    || self.temporal_has_milliseconds(kind)
                {
                    return true;
                }
                let step = self.temporal_step_spec(kind).step.unwrap_or(60_000);
                step % i128::from(MS_PER_MINUTE) != 0
                    || self
                        .temporal_min_precision_base(kind)
                        .is_some_and(|base| base % i128::from(MS_PER_MINUTE) != 0)
            }
            _ => false,
        }
    }

    pub fn temporal_segment_count(&self) -> usize {
        match self.temporal_type() {
            Some(TemporalKind::Date) => 3,
            Some(TemporalKind::Time) => {
                if self.temporal_has_milliseconds(TemporalKind::Time) {
                    4
                } else if self.temporal_has_seconds(TemporalKind::Time) {
                    3
                } else {
                    2
                }
            }
            Some(TemporalKind::DateTimeLocal) => {
                if self.temporal_has_milliseconds(TemporalKind::DateTimeLocal) {
                    7
                } else if self.temporal_has_seconds(TemporalKind::DateTimeLocal) {
                    6
                } else {
                    5
                }
            }
            Some(TemporalKind::Month) => 2,
            Some(TemporalKind::Week) => 2,
            _ => 0,
        }
    }

    fn temporal_field_at(&self, kind: TemporalKind, index: usize) -> Option<usize> {
        segment_field(
            kind,
            index,
            self.temporal_has_seconds(kind),
            self.temporal_has_milliseconds(kind),
        )
    }

    fn temporal_fields_from_value(&self, kind: TemporalKind) -> Option<[u32; 8]> {
        let mut fields = [SEGMENT_NONE; 8];
        match kind {
            TemporalKind::Date => {
                let (y, m, d) = parse_date_string(&self.input_value)?;
                fields[F_YEAR] = y as u32;
                fields[F_MONTH] = m as u32;
                fields[F_DAY] = d as u32;
            }
            TemporalKind::Time => {
                let t = parse_time_parts(&self.input_value)?;
                fields[F_HOUR] = t.hour;
                fields[F_MINUTE] = t.minute;
                if t.has_second {
                    fields[F_SECOND] = t.second;
                }
                if t.has_ms {
                    fields[F_MS] = t.ms;
                }
            }
            TemporalKind::DateTimeLocal => {
                let (y, m, d, t) = parse_datetime_local_parts(&self.input_value)?;
                fields[F_YEAR] = y as u32;
                fields[F_MONTH] = m as u32;
                fields[F_DAY] = d as u32;
                fields[F_HOUR] = t.hour;
                fields[F_MINUTE] = t.minute;
                if t.has_second {
                    fields[F_SECOND] = t.second;
                }
                if t.has_ms {
                    fields[F_MS] = t.ms;
                }
            }
            TemporalKind::Month => {
                let (y, m) = parse_month_string(&self.input_value)?;
                fields[F_YEAR] = y as u32;
                fields[F_MONTH] = m as u32;
            }
            TemporalKind::Week => {
                let (y, w) = parse_week_string(&self.input_value)?;
                fields[F_YEAR] = y as u32;
                fields[F_WEEK] = w as u32;
            }
        }
        Some(fields)
    }

    fn temporal_ensure_fields(&mut self, kind: TemporalKind) -> bool {
        if let Some(fields) = self.temporal_fields_from_value(kind) {
            self.segment_fields = fields;
        }
        self.segment_fields.iter().any(|&v| v != SEGMENT_NONE)
    }

    fn temporal_string_from_fields(
        &self,
        kind: TemporalKind,
        fields: [u32; 8],
    ) -> Option<String> {
        let get = |idx: usize| -> Option<u32> {
            let v = fields[idx];
            (v != SEGMENT_NONE).then_some(v)
        };
        match kind {
            TemporalKind::Date => {
                let y = get(F_YEAR)? as i64;
                let m = get(F_MONTH)? as i64;
                let d = get(F_DAY)? as i64;
                if !(1..=12).contains(&m) || !(1..=31).contains(&d) || !(1..=275_760).contains(&y) {
                    return None;
                }
                let s = format!("{y:04}-{m:02}-{d:02}");
                parse_date_string(&s).map(|_| s)
            }
            TemporalKind::Time => {
                let h = get(F_HOUR)?;
                let mi = get(F_MINUTE)?;
                if h > 23 || mi > 59 {
                    return None;
                }
                let sec = get(F_SECOND);
                let frac = get(F_MS);
                let s = if let Some(ms) = frac {
                    let sec = sec.unwrap_or(0);
                    if sec > 59 || ms > 999 {
                        return None;
                    }
                    format!("{h:02}:{mi:02}:{sec:02}.{ms:03}")
                } else if let Some(sec) = sec {
                    if sec > 59 {
                        return None;
                    }
                    format!("{h:02}:{mi:02}:{sec:02}")
                } else {
                    format!("{h:02}:{mi:02}")
                };
                parse_time_parts(&s).map(|_| s)
            }
            TemporalKind::DateTimeLocal => {
                let y = get(F_YEAR)? as i64;
                let m = get(F_MONTH)? as i64;
                let d = get(F_DAY)? as i64;
                let h = get(F_HOUR)?;
                let mi = get(F_MINUTE)?;
                if h > 23
                    || mi > 59
                    || !(1..=12).contains(&m)
                    || !(1..=31).contains(&d)
                    || !(1..=275_760).contains(&y)
                {
                    return None;
                }
                let sec = get(F_SECOND).unwrap_or(0);
                let ms = get(F_MS).unwrap_or(0);
                if sec > 59 || ms > 999 {
                    return None;
                }
                let raw = if get(F_MS).is_some() {
                    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{sec:02}.{ms:03}")
                } else if get(F_SECOND).is_some() {
                    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{sec:02}")
                } else {
                    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}")
                };
                let normalized = sanitize_datetime_local_string(&raw);
                if normalized.is_empty() {
                    None
                } else {
                    Some(normalized)
                }
            }
            TemporalKind::Month => {
                let y = get(F_YEAR)? as i64;
                let m = get(F_MONTH)? as i64;
                if !(1..=12).contains(&m) || !(1..=275_760).contains(&y) {
                    return None;
                }
                let s = format!("{y:04}-{m:02}");
                parse_month_string(&s).map(|_| s)
            }
            TemporalKind::Week => {
                let y = get(F_YEAR)? as i64;
                let w = get(F_WEEK)? as i64;
                if !(1..=53).contains(&w) || !(1..=275_760).contains(&y) {
                    return None;
                }
                let s = format!("{y:04}-W{w:02}");
                parse_week_string(&s).map(|_| s)
            }
        }
    }

    fn temporal_commit(
        &mut self,
        kind: TemporalKind,
        old_value: &str,
        old_bad: bool,
        old_fields: [u32; 8],
        old_segment: u8,
    ) -> SegmentOutcome {
        let all_empty = self
            .segment_fields
            .iter()
            .all(|&value| value == SEGMENT_NONE);
        let resolved = if all_empty {
            None
        } else {
            self.temporal_string_from_fields(kind, self.segment_fields)
        };
        match resolved {
            Some(s) => {
                self.input_value = s;
                self.bad_input = false;
            }
            None => {
                self.input_value.clear();
                // Chrome 159: deleting every populated segment leaves an empty
                // optional date/time control valid with badInput cleared.
                self.bad_input = !all_empty;
            }
        }
        if self.input_value != old_value {
            self.selection = None;
            SegmentOutcome::ValueChanged
        } else if self.bad_input != old_bad
            || self.segment_fields != old_fields
            || self.input_segment != old_segment
        {
            SegmentOutcome::StateOnly
        } else {
            SegmentOutcome::Unchanged
        }
    }

    /// Seconds field arrows follow the allowed-step grid used by Chrome's
    /// time editor: with the default 60s step only second 0 is valid, so an
    /// arrow on `10:20:30` snaps to `10:20:00`, while step<=1s moves by 1s.
    fn temporal_second_arrow(&self, kind: TemporalKind, current: u32, up: bool) -> u32 {
        let step_ms = self.temporal_step_spec(kind).step;
        let step_seconds: i64 = match step_ms {
            Some(ms) if ms % 1_000 == 0 => {
                i64::try_from(ms / 1_000).unwrap_or(60).max(1)
            }
            _ => 1,
        };
        let current = i64::from(current);
        if up {
            let next = (current / step_seconds + 1) * step_seconds;
            if next <= 59 { next as u32 } else { 0 }
        } else if current % step_seconds == 0 {
            if current == 0 {
                ((59 / step_seconds) * step_seconds) as u32
            } else {
                (current - step_seconds) as u32
            }
        } else {
            ((current / step_seconds) * step_seconds) as u32
        }
    }

    pub fn temporal_segment_step(&mut self, up: bool) -> SegmentOutcome {
        let Some(kind) = self.temporal_type() else {
            return SegmentOutcome::Unchanged;
        };
        let old_value = self.input_value.clone();
        let old_bad = self.bad_input;
        let old_fields = self.segment_fields;
        let old_segment = self.input_segment;
        let any = self.temporal_ensure_fields(kind);
        if !any {
            self.bad_input = true;
            return SegmentOutcome::StateOnly;
        }
        let count = self.temporal_segment_count().max(1);
        let seg = (self.input_segment as usize).min(count - 1);
        self.input_segment = seg as u8;
        let Some(field) = self.temporal_field_at(kind, seg) else {
            return SegmentOutcome::Unchanged;
        };
        let current = self.segment_fields[field];
        let next_value = if current == SEGMENT_NONE {
            if field == F_SECOND {
                self.temporal_second_arrow(kind, 0, up)
            } else if up {
                segment_min_value(field)
            } else {
                segment_max_value(field)
            }
        } else {
            let v = current;
            match field {
                F_YEAR => {
                    if up {
                        if v >= 275_760 { 1 } else { v + 1 }
                    } else if v <= 1 {
                        275_760
                    } else {
                        v - 1
                    }
                }
                F_MONTH => {
                    if up {
                        if v >= 12 { 1 } else { v + 1 }
                    } else if v <= 1 {
                        12
                    } else {
                        v - 1
                    }
                }
                F_DAY => {
                    if up {
                        if v >= 31 { 1 } else { v + 1 }
                    } else if v <= 1 {
                        31
                    } else {
                        v - 1
                    }
                }
                F_HOUR => {
                    if up {
                        if v >= 23 { 0 } else { v + 1 }
                    } else if v == 0 {
                        23
                    } else {
                        v - 1
                    }
                }
                F_MINUTE => {
                    if up {
                        if v >= 59 { 0 } else { v + 1 }
                    } else if v == 0 {
                        59
                    } else {
                        v - 1
                    }
                }
                F_SECOND => self.temporal_second_arrow(kind, v, up),
                F_WEEK => {
                    if up {
                        if v >= 53 { 1 } else { v + 1 }
                    } else if v <= 1 {
                        0
                    } else {
                        v - 1
                    }
                }
                F_MS => {
                    let delta = match self.temporal_step_spec(kind).step {
                        Some(ms) if ms > 0 && ms < 1_000 => ms as u32,
                        _ => 1,
                    };
                    if up {
                        if v + delta <= 999 { v + delta } else { 0 }
                    } else if v >= delta {
                        v - delta
                    } else {
                        999
                    }
                }
                _ => v,
            }
        };
        let subsecond_step =
            matches!(self.temporal_step_spec(kind).step, Some(ms) if ms % 1_000 != 0);
        if field == F_SECOND && self.segment_fields[F_MS] == SEGMENT_NONE && subsecond_step {
            self.segment_fields[F_MS] = 0;
        }
        self.segment_fields[field] = next_value;
        self.input_buffer.clear();
        let outcome = self.temporal_commit(kind, &old_value, old_bad, old_fields, old_segment);
        if outcome == SegmentOutcome::ValueChanged {
            self.dirty_value = true;
            self.user_edited = true;
        }
        outcome
    }

    pub fn temporal_segment_move(&mut self, right: bool) -> bool {
        if self.temporal_type().is_none() {
            return false;
        }
        let count = self.temporal_segment_count().max(1);
        let cur = (self.input_segment as usize).min(count - 1);
        let next = if right {
            (cur + 1).min(count - 1)
        } else {
            cur.saturating_sub(1)
        };
        self.input_segment = next as u8;
        self.input_buffer.clear();
        true
    }

    pub fn temporal_segment_clear(&mut self) -> SegmentOutcome {
        let Some(kind) = self.temporal_type() else {
            return SegmentOutcome::Unchanged;
        };
        let old_value = self.input_value.clone();
        let old_bad = self.bad_input;
        let old_fields = self.segment_fields;
        let old_segment = self.input_segment;
        let any = self.temporal_ensure_fields(kind);
        if !any {
            // Chrome 159: clearing an empty editor leaves an optional control
            // valid (badInput false) instead of creating badInput.
            self.bad_input = false;
            return if old_bad != self.bad_input {
                SegmentOutcome::StateOnly
            } else {
                SegmentOutcome::Unchanged
            };
        }
        let count = self.temporal_segment_count().max(1);
        let seg = (self.input_segment as usize).min(count - 1);
        self.input_segment = seg as u8;
        let Some(field) = self.temporal_field_at(kind, seg) else {
            return SegmentOutcome::Unchanged;
        };
        self.segment_fields[field] = SEGMENT_NONE;
        self.input_buffer.clear();
        let outcome = self.temporal_commit(kind, &old_value, old_bad, old_fields, old_segment);
        if outcome == SegmentOutcome::ValueChanged {
            self.dirty_value = true;
            self.user_edited = true;
        }
        outcome
    }

    pub fn temporal_segment_input(&mut self, digit: char) -> SegmentOutcome {
        let Some(kind) = self.temporal_type() else {
            return SegmentOutcome::Unchanged;
        };
        let Some(d) = digit.to_digit(10) else {
            return SegmentOutcome::Unchanged;
        };
        let old_value = self.input_value.clone();
        let old_bad = self.bad_input;
        let old_fields = self.segment_fields;
        let old_segment = self.input_segment;
        let _ = self.temporal_ensure_fields(kind);
        let count = self.temporal_segment_count().max(1);
        let seg = (self.input_segment as usize).min(count - 1);
        self.input_segment = seg as u8;
        let Some(field) = self.temporal_field_at(kind, seg) else {
            return SegmentOutcome::Unchanged;
        };
        let max = u64::from(segment_max_value(field));
        let max_digits = match field {
            F_YEAR => 6,
            F_MS => 3,
            _ => 2,
        };
        let mut buf = std::mem::take(&mut self.input_buffer);
        let candidate = if buf.is_empty() {
            u64::from(d)
        } else {
            buf.parse::<u64>().unwrap_or(0) * 10 + u64::from(d)
        };
        if candidate <= max && buf.len() < max_digits {
            buf.push(char::from_digit(d, 10).unwrap_or('0'));
            self.segment_fields[field] = candidate as u32;
            let auto = if field == F_YEAR {
                buf.len() >= max_digits
            } else {
                buf.len() >= max_digits || candidate * 10 > max
            };
            if auto {
                buf.clear();
                let next = if seg + 1 < count { seg + 1 } else { seg };
                self.input_segment = next as u8;
            }
            self.input_buffer = buf;
        } else if !buf.is_empty() {
            buf.clear();
            let next = if seg + 1 < count { seg + 1 } else { seg };
            self.input_segment = next as u8;
            self.input_buffer = String::new();
            let outcome = self.temporal_segment_input(digit);
            return if outcome == SegmentOutcome::Unchanged
                && (self.input_segment != old_segment
                    || self.segment_fields != old_fields
                    || self.bad_input != old_bad)
            {
                SegmentOutcome::StateOnly
            } else {
                outcome
            };
        } else {
            self.input_buffer = buf;
            return SegmentOutcome::Unchanged;
        }
        let outcome = self.temporal_commit(kind, &old_value, old_bad, old_fields, old_segment);
        if outcome == SegmentOutcome::ValueChanged {
            self.dirty_value = true;
            self.user_edited = true;
        }
        outcome
    }

    pub fn is_text_control(&self) -> bool {
        self.tag_name == "textarea"
            || (self.tag_name == "input"
                && !matches!(
                    self.get_attr("type")
                        .unwrap_or("text")
                        .to_ascii_lowercase()
                        .as_str(),
                    "hidden"
                        | "button"
                        | "reset"
                        | "submit"
                        | "radio"
                        | "checkbox"
                        | "image"
                        | "file"
                        | "range"
                        | "color"
                ))
    }
    pub fn can_edit(&self) -> bool {
        self.is_text_control() && !self.disabled && self.get_attr("readonly").is_none()
    }
    pub fn selection_ends(&self) -> (usize, usize) {
        let s = &self.input_value;
        // An untouched text control has its selection at the start (Chrome 159).
        let (anchor, caret) = self.selection.unwrap_or((0, 0));
        (
            s.floor_char_boundary(anchor.min(s.len())),
            s.floor_char_boundary(caret.min(s.len())),
        )
    }
    pub fn selection_range(&self) -> Range<usize> {
        let (a, b) = self.selection_ends();
        a.min(b)..a.max(b)
    }
    pub fn selection_utf16(&self) -> (usize, usize) {
        let range = self.selection_range();
        let start = self.input_value[..range.start].encode_utf16().count();
        (
            start,
            start + self.input_value[range].encode_utf16().count(),
        )
    }
    pub fn utf16_to_byte(&self, offset: usize) -> usize {
        let mut units = 0;
        for (i, c) in self.input_value.char_indices() {
            units += c.len_utf16();
            if units > offset {
                return i;
            }
        }
        self.input_value.len()
    }
    pub fn set_selection_utf16(&mut self, start: usize, end: usize, backward: bool) {
        let end_byte = self.utf16_to_byte(end);
        let start_byte = self.utf16_to_byte(start).min(end_byte);
        self.selection = Some(if backward {
            (end_byte, start_byte)
        } else {
            (start_byte, end_byte)
        });
    }
    pub fn assign_value(&mut self, value: String) {
        self.dirty_value = true;
        self.user_edited = false;
        self.clear_edit_state();
        if value != self.input_value {
            self.input_value = value;
            // Assigning `value` moves the caret to the end of the new value
            // (Chrome 159).
            let end = self.input_value.len();
            self.selection = Some((end, end));
            self.selection_backward = false;
        }
    }
    pub fn replace_range(&mut self, range: Range<usize>, text: &str) {
        self.user_edited = false;
        let mut pos = range.start + text.len();
        self.input_value.replace_range(range, text);
        match self.input_kind() {
            InputKind::Number => {
                // Clipboard deletion/insertion paths replace the buffer directly
                // and must keep number badInput in sync (Chrome 159 Ctrl+X).
                self.refresh_number_bad_input();
            }
            InputKind::Temporal(_) => {
                // Shared editing/cut paths replace `input_value` directly; drop
                // stale segment buffers and keep the serialized value canonical.
                let sanitized = self.sanitize_proposed_value(&self.input_value);
                if sanitized != self.input_value {
                    self.input_value = sanitized;
                }
                pos = pos.min(self.input_value.len());
                self.clear_edit_state();
            }
            InputKind::Range | InputKind::Other => {}
        }
        self.selection = Some((pos, pos));
        self.selection_backward = false;
        self.dirty_value = true;
    }

    /// Apply length limits to inserted text, never to existing user input.
    pub fn prepare_input(&self, text: &str) -> String {
        let mut result = if self.tag_name == "input" {
            text.replace(['\n', '\r'], "")
        } else {
            text.replace("\r\n", "\n").replace('\r', "\n")
        };
        if let Some(maximum) = self
            .get_attr("maxlength")
            .and_then(|v| v.trim().parse::<usize>().ok())
        {
            let range = self.selection_range();
            let retained = self.input_value[..range.start].encode_utf16().count()
                + self.input_value[range.end..].encode_utf16().count();
            let mut space = maximum.saturating_sub(retained);
            for (i, c) in result.char_indices() {
                if c.len_utf16() > space {
                    result.truncate(i);
                    break;
                }
                space -= c.len_utf16();
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::{
        F_DAY, F_MONTH, F_MS, F_SECOND, F_YEAR, SegmentOutcome, TemporalKind,
        format_decimal_number, format_js_number, number_typing_char, parse_valid_number,
        sanitize_number_value,
    };
    use crate::parse_html;

    #[test]
    fn range_spec_defaults_snapping_clamping_and_any_step() {
        let doc = parse_html(
            r#"
            <input id="d" type="range">
            <input id="s" type="range" min="0" max="10" step="3" value="11">
            <input id="f" type="range" min="0" max="1" step="0.1" value="0.30000000000000004">
            <input id="a" type="range" min="10" max="20" step="any" value="12.345">
            <input id="inv" type="range" min="50" max="10" value="30">
            "#,
        );
        let d = doc.as_element(doc.get_element_by_id("d").unwrap()).unwrap();
        assert_eq!(d.range_value(), 50.0);
        assert_eq!(d.range_value_string(), "50");

        // min=0, max=10, step=3 -> max valid step is 9, not 12.
        let s = doc.as_element(doc.get_element_by_id("s").unwrap()).unwrap();
        assert_eq!(s.range_value_string(), "9");
        assert_eq!(s.range_spec().format(s.range_spec().value_from_fraction(0.0)), "0");
        assert_eq!(s.range_spec().format(s.range_spec().value_from_fraction(1.0)), "9");

        // Fractional step avoids float noise.
        let f = doc.as_element(doc.get_element_by_id("f").unwrap()).unwrap();
        assert_eq!(f.range_value_string(), "0.3");

        // step="any" keeps arbitrary finite values in [min, max].
        let a = doc.as_element(doc.get_element_by_id("a").unwrap()).unwrap();
        assert_eq!(a.range_value_string(), "12.345");
        assert!(a.range_spec().step.is_none());

        // max < min clamps max to min.
        let inv = doc.as_element(doc.get_element_by_id("inv").unwrap()).unwrap();
        assert_eq!(inv.range_value_string(), "50");
        assert_eq!(inv.range_spec().fraction(50.0), 0.0);
    }

    #[test]
    fn range_spec_extreme_bounds_never_overflow_or_recurse() {
        let doc = parse_html(
            r#"
            <input id="ext" type="range" min="-1e308" max="1e308">
            <input id="extstep" type="range" min="-1e308" max="1e308" step="1e307">
            <input id="extany" type="range" min="-1e308" max="1e308" step="any">
            "#,
        );
        let ext = doc.as_element(doc.get_element_by_id("ext").unwrap()).unwrap();
        let spec = ext.range_spec();
        assert_eq!(ext.range_value(), 0.0);
        assert_eq!(spec.sanitize(f64::NAN), 0.0);
        assert_eq!(spec.sanitize(f64::INFINITY), 0.0);
        assert_eq!(spec.fraction(0.0), 0.5);
        assert_eq!(spec.value_from_fraction(0.0), -1e308);
        assert_eq!(spec.value_from_fraction(1.0), 1e308);
        assert_eq!(spec.step_by(1e308, 1e308), 1e308);
        assert_eq!(spec.step_by(-1e308, -1e308), -1e308);

        let extstep = doc
            .as_element(doc.get_element_by_id("extstep").unwrap())
            .unwrap();
        let sspec = extstep.range_spec();
        assert_eq!(extstep.range_value(), 0.0);
        assert_eq!(sspec.value_from_fraction(0.0), -1e308);
        assert_eq!(sspec.value_from_fraction(1.0), 1e308);
        assert!(sspec.page_delta().is_finite());

        let extany = doc
            .as_element(doc.get_element_by_id("extany").unwrap())
            .unwrap();
        let aspec = extany.range_spec();
        assert_eq!(extany.range_value(), 0.0);
        assert!(aspec.step_delta().is_finite() && aspec.step_delta() > 0.0);
        assert!(aspec.page_delta().is_finite() && aspec.page_delta() > 0.0);
    }

    #[test]
    fn range_spec_uses_value_attr_as_step_base_when_min_is_absent() {
        let doc = parse_html(
            r#"
            <input id="odd" type="range" step="2" value="1">
            <input id="half" type="range" max="5" step="2" value="1.5">
            "#,
        );
        let odd = doc.as_element(doc.get_element_by_id("odd").unwrap()).unwrap();
        let ospec = odd.range_spec();
        assert_eq!(ospec.step_base, 1.0);
        assert_eq!(odd.range_value_string(), "1");
        assert_eq!(ospec.format(ospec.value_from_fraction(0.0)), "1");
        assert_eq!(ospec.format(ospec.value_from_fraction(1.0)), "99");
        assert_eq!(ospec.format(ospec.step_by(1.0, 2.0)), "3");
        assert_eq!(ospec.format(ospec.step_by(1.0, -2.0)), "1");

        let half = doc
            .as_element(doc.get_element_by_id("half").unwrap())
            .unwrap();
        let hspec = half.range_spec();
        assert_eq!(hspec.step_base, 1.5);
        assert_eq!(half.range_value_string(), "1.5");
        assert_eq!(hspec.format(hspec.value_from_fraction(0.0)), "1.5");
        assert_eq!(hspec.format(hspec.value_from_fraction(1.0)), "3.5");
    }

    #[test]
    fn range_spec_preserves_high_precision_sub_1e_minus_10_steps() {
        let doc = parse_html(
            r#"<input id="tiny" type="range" min="0" max="4e-12" step="1e-12" value="3e-12">"#,
        );
        let tiny = doc.as_element(doc.get_element_by_id("tiny").unwrap()).unwrap();
        let spec = tiny.range_spec();
        assert!(spec.step_decimals > 10);
        assert!((tiny.range_value() - 3e-12).abs() <= 1e-24);
        assert_eq!(tiny.range_value_string().parse::<f64>().unwrap(), 3e-12);
        let stepped = spec.step_by(tiny.range_value(), spec.step_delta());
        assert!((stepped - 4e-12).abs() <= 1e-24);
        assert_eq!(spec.format(stepped).parse::<f64>().unwrap(), 4e-12);
    }

    #[test]
    fn range_spec_rounds_negative_half_step_ties_toward_larger_value() {
        let doc = parse_html(r#"<input id="r" type="range" step="2" value="5">"#);
        let r = doc.as_element(doc.get_element_by_id("r").unwrap()).unwrap();
        let spec = r.range_spec();
        assert_eq!(spec.step_base, 5.0);
        // 2 is halfway between 1 and 3 (val_q = -1.5) -> must choose larger value 3, not 1.
        assert_eq!(spec.format(2.0), "3");
        // 4 is halfway between 3 and 5 (val_q = -0.5) -> must choose larger value 5, not 3.
        assert_eq!(spec.format(4.0), "5");
        // 1.9 is strictly closer to 1 -> must round to 1.
        assert_eq!(spec.format(1.9), "1");
    }

    #[test]
    fn range_constraint_changes_persist_sanitized_value() {
        let mut doc = parse_html(r#"<input id="r" type="range" value="80">"#);
        let id = doc.get_element_by_id("r").unwrap();
        assert_eq!(doc.as_element(id).unwrap().range_value_string(), "80");

        doc.set_attribute(id, "max", "40");
        assert_eq!(doc.as_element(id).unwrap().input_value, "40");
        assert_eq!(doc.as_element(id).unwrap().range_value_string(), "40");

        // Expanding max back to 100 must keep the clamped value 40 rather than restoring 80.
        doc.set_attribute(id, "max", "100");
        assert_eq!(doc.as_element(id).unwrap().input_value, "40");
        assert_eq!(doc.as_element(id).unwrap().range_value_string(), "40");
    }

    #[test]
    fn progress_sanitization_matches_chrome_159() {
        // Probe: target/agent-tools/chrome-compare/output-progress-meter/probe_idl.py
        // and probe_idl2.py (Chrome 159.0.8154.113).
        let doc = parse_html(
            r#"
            <progress id="def"></progress>
            <progress id="half" value="0.5"></progress>
            <progress id="neg" value="-1"></progress>
            <progress id="over" value="5"></progress>
            <progress id="max0" max="0" value="0.5"></progress>
            <progress id="maxneg" max="-5" value="0.5"></progress>
            <progress id="bad" value="abc"></progress>
            <progress id="empty" value=""></progress>
            <progress id="inf" value="Infinity"></progress>
            <progress id="maxinf" max="Infinity" value="0.5"></progress>
            <progress id="max10" max="10" value="5"></progress>
            <progress id="maxhalf" max="0.5" value="0.5"></progress>
            "#,
        );
        let el = |id: &str| doc.as_element(doc.get_element_by_id(id).unwrap()).unwrap();
        let d = el("def");
        assert_eq!((d.progress_value(), d.progress_max(), d.progress_position()), (0.0, 1.0, -1.0));
        assert!(d.is_indeterminate_progress());
        assert_eq!((el("half").progress_value(), el("half").progress_position()), (0.5, 0.5));
        assert!(!el("half").is_indeterminate_progress());
        assert_eq!((el("neg").progress_value(), el("neg").progress_position()), (0.0, 0.0));
        assert_eq!((el("over").progress_value(), el("over").progress_position()), (1.0, 1.0));
        assert_eq!(el("max0").progress_max(), 1.0);
        assert_eq!(el("maxneg").progress_max(), 1.0);
        assert_eq!((el("bad").progress_value(), el("bad").progress_position()), (0.0, 0.0));
        assert_eq!((el("empty").progress_value(), el("empty").progress_position()), (0.0, 0.0));
        assert_eq!((el("inf").progress_value(), el("inf").progress_position()), (0.0, 0.0));
        assert_eq!(el("maxinf").progress_max(), 1.0);
        assert_eq!((el("max10").progress_value(), el("max10").progress_position()), (5.0, 0.5));
        assert_eq!((el("maxhalf").progress_value(), el("maxhalf").progress_position()), (0.5, 1.0));
        // Every value attribute, even invalid, makes progress determinate.
        assert!(!el("bad").is_indeterminate_progress());
        assert!(!el("empty").is_indeterminate_progress());
    }

    #[test]
    fn meter_sanitization_and_regions_match_chrome_159() {
        // Probes: probe_idl.py, probe_idl2.py, probe_misc.py, probe_codex7.py
        // (Chrome 159.0.8154.113).
        let doc = parse_html(
            r#"
            <meter id="def"></meter>
            <meter id="m1" min="-1" max="1" value="0"></meter>
            <meter id="m2" min="2" max="1" value="5"></meter>
            <meter id="m3" low="-5" value="0.5"></meter>
            <meter id="m4" low="5" value="0.5"></meter>
            <meter id="m5" high="-5" value="0.5"></meter>
            <meter id="m6" low="0.8" high="0.2" value="0.5"></meter>
            <meter id="m7" optimum="-5" value="0.5"></meter>
            <meter id="m8" optimum="5" value="0.5"></meter>
            <meter id="m9" min="1" max="1" low="0" high="2" optimum="0" value="5"></meter>
            <meter id="m10" value="abc" min="abc" max="abc" low="abc" high="abc" optimum="abc"></meter>
            <meter id="m11" min="-1" max="1"></meter>
            <meter id="m12" min="-1" max="1" value="invalid"></meter>
            <meter id="m13" min="0.5" max="2"></meter>
            <meter id="m14" min="0.5" max="2" value="abc"></meter>
            <meter id="m15" min="0.5" max="2" value="0"></meter>
            "#,
        );
        let el = |id: &str| doc.as_element(doc.get_element_by_id(id).unwrap()).unwrap();
        let s = el("def").meter_spec();
        assert_eq!((s.min, s.max, s.low, s.high, s.optimum, s.value), (0.0, 1.0, 0.0, 1.0, 0.5, 0.0));
        let s = el("m1").meter_spec();
        assert_eq!((s.min, s.max, s.low, s.high, s.optimum, s.value), (-1.0, 1.0, -1.0, 1.0, 0.0, 0.0));
        let s = el("m2").meter_spec();
        assert_eq!((s.min, s.max, s.low, s.high, s.optimum, s.value), (2.0, 2.0, 2.0, 2.0, 2.0, 2.0));
        let s = el("m3").meter_spec();
        assert_eq!((s.low, s.high), (0.0, 1.0));
        let s = el("m4").meter_spec();
        assert_eq!((s.low, s.high), (1.0, 1.0));
        let s = el("m5").meter_spec();
        assert_eq!((s.low, s.high), (0.0, 0.0));
        let s = el("m6").meter_spec();
        assert_eq!((s.low, s.high), (0.8, 0.8));
        let s = el("m7").meter_spec();
        assert_eq!(s.optimum, 0.0);
        let s = el("m8").meter_spec();
        assert_eq!(s.optimum, 1.0);
        let s = el("m9").meter_spec();
        assert_eq!((s.min, s.max, s.low, s.high, s.optimum, s.value), (1.0, 1.0, 1.0, 1.0, 1.0, 1.0));
        let s = el("m10").meter_spec();
        assert_eq!((s.min, s.max, s.low, s.high, s.optimum, s.value), (0.0, 1.0, 0.0, 1.0, 0.5, 0.0));
        // Missing/invalid value defaults to zero before clamping into [min, max]
        // (probe_codex7.py: Chrome reports value 0 and paints half-filled).
        let s = el("m11").meter_spec();
        assert_eq!((s.min, s.max, s.low, s.high, s.optimum, s.value), (-1.0, 1.0, -1.0, 1.0, 0.0, 0.0));
        assert_eq!(s.fraction(), 0.5);
        let s = el("m12").meter_spec();
        assert_eq!((s.min, s.max, s.low, s.high, s.optimum, s.value), (-1.0, 1.0, -1.0, 1.0, 0.0, 0.0));
        assert_eq!(s.fraction(), 0.5);
        for id in ["m13", "m14", "m15"] {
            let s = el(id).meter_spec();
            assert_eq!(
                (s.min, s.max, s.low, s.high, s.optimum, s.value),
                (0.5, 2.0, 0.5, 2.0, 1.25, 0.5),
                "{id}"
            );
            assert_eq!(s.fraction(), 0.0, "{id}");
        }

        // Region boundaries measured on screenshots (probe_misc.py):
        // optimum in the middle: [low, high] inclusive is optimum.
        let mk = |low: &str, high: &str, optimum: &str, value: &str| {
            let attrs = format!(
                r#"<meter low="{low}" high="{high}" optimum="{optimum}" value="{value}"></meter>"#
            );
            let d = parse_html(&attrs);
            let root = d.root();
            let id = d
                .descendant_ids(root)
                .into_iter()
                .find(|&n| d.as_element(n).is_some_and(|e| e.tag_name == "meter"))
                .unwrap();
            d.as_element(id).unwrap().meter_spec()
        };
        use super::MeterQuality::{EvenLessGood, Optimum, SubOptimum};
        assert_eq!(mk("0.25", "0.75", "0.5", "0.249").quality(), SubOptimum);
        assert_eq!(mk("0.25", "0.75", "0.5", "0.25").quality(), Optimum);
        assert_eq!(mk("0.25", "0.75", "0.5", "0.75").quality(), Optimum);
        assert_eq!(mk("0.25", "0.75", "0.5", "0.751").quality(), SubOptimum);
        // optimum in the upper region: high belongs to the upper region.
        assert_eq!(mk("0.25", "0.75", "0.9", "0.249").quality(), EvenLessGood);
        assert_eq!(mk("0.25", "0.75", "0.9", "0.25").quality(), SubOptimum);
        assert_eq!(mk("0.25", "0.75", "0.9", "0.75").quality(), Optimum);
        assert_eq!(mk("0.25", "0.75", "0.9", "0.9").quality(), Optimum);
        // optimum in the lower region: low belongs to the lower region.
        assert_eq!(mk("0.25", "0.75", "0.1", "0.25").quality(), Optimum);
        assert_eq!(mk("0.25", "0.75", "0.1", "0.75").quality(), SubOptimum);
        assert_eq!(mk("0.25", "0.75", "0.1", "0.9").quality(), EvenLessGood);
        assert_eq!(mk("0.25", "0.75", "0.5", "0.5").fraction(), 0.5);
        // Equal low and high do not change the default 0..1 value range.
        let mut full = mk("1", "1", "1", "1");
        assert_eq!((full.min, full.max, full.fraction()), (0.0, 1.0, 1.0));
        full.min = full.max;
        assert_eq!(full.fraction(), 0.0);
    }

    #[test]
    fn range_spec_distant_step_base_avoids_cancellation() {
        let doc = parse_html(
            r#"<input id="r1" type="range" value="10000000000000000" step="1">
               <input id="r3" type="range" value="10000000000000000" step="3">
               <input id="rh" type="range" value="1000000000000000.5" step="1">"#,
        );
        let r1 = doc.as_element(doc.get_element_by_id("r1").unwrap()).unwrap();
        let s1 = r1.range_spec();
        assert_eq!(s1.format(s1.sanitize(0.0)), "0");
        assert_eq!(s1.format(s1.sanitize(1.0)), "1");
        assert_eq!(s1.format(s1.sanitize(3.0)), "3");
        assert_eq!(s1.format(s1.step_by(0.0, s1.step_delta())), "1");
        assert_eq!(s1.format(s1.sanitize(2.5)), "3");

        // 1e16 % 3 == 1, so valid grid in 0..100 is 1, 4, 7, ..., 100.
        let r3 = doc.as_element(doc.get_element_by_id("r3").unwrap()).unwrap();
        let s3 = r3.range_spec();
        assert_eq!(s3.format(s3.sanitize(0.0)), "1");
        assert_eq!(s3.format(s3.sanitize(1.0)), "1");
        assert_eq!(s3.format(s3.sanitize(2.5)), "4");
        assert_eq!(s3.format(s3.step_by(1.0, s3.step_delta())), "4");

        // 1e15 + 0.5 has exact fractional remainder 0.5 mod 1.0 -> valid grid 0.5, 1.5, ..., 99.5.
        let rh = doc.as_element(doc.get_element_by_id("rh").unwrap()).unwrap();
        let sh = rh.range_spec();
        assert_eq!(sh.format(sh.sanitize(0.99)), "0.5");
        assert_eq!(sh.format(sh.sanitize(1.0)), "1.5");
        assert_eq!(sh.format(sh.sanitize(1.01)), "1.5");
    }

    #[test]
    fn number_formatter_and_parser_match_chrome_measurements() {
        // Chrome 159: input-number-datetime/probe_values.py, probe_edge.py.
        assert_eq!(sanitize_number_value("5"), "5");
        assert_eq!(sanitize_number_value(" 5"), "");
        assert_eq!(sanitize_number_value("+5"), "");
        assert_eq!(sanitize_number_value("5."), "");
        assert_eq!(sanitize_number_value("5.e1"), "5.e1");
        assert_eq!(sanitize_number_value("1e3"), "1e3");
        assert_eq!(sanitize_number_value("-0"), "-0");
        assert_eq!(sanitize_number_value("1e999"), "");
        assert_eq!(sanitize_number_value("1e-999"), "1e-999");
        assert_eq!(sanitize_number_value(".5"), ".5");
        assert_eq!(sanitize_number_value("0x10"), "");
        assert_eq!(sanitize_number_value("Infinity"), "");
        assert!(parse_valid_number("-0").is_some());
        assert!(!parse_valid_number("-0").unwrap().is_sign_negative());
        assert_eq!(format_js_number(1e21), "1e+21");
        assert_eq!(format_js_number(1e-7), "1e-7");
        assert_eq!(format_js_number(0.000001), "0.000001");
        assert_eq!(format_js_number(1e20), "100000000000000000000");
        assert_eq!(format_js_number(0.30000000000000004), "0.30000000000000004");
        assert_eq!(format_js_number(-0.0), "0");
    }

    #[test]
    fn number_and_temporal_stepping_and_sanitization() {
        let mut doc = parse_html(
            r#"
            <input id="n" type="number" min="0" max="10" step="3" value="10">
            <input id="d" type="date" value="2024-01-15">
            <input id="t" type="time" step="0.5" value="10:00:00.5">
            <input id="dt" type="datetime-local" value="2024-01-15 10:00:00.500">
            <input id="m" type="month" value="2024-12">
            <input id="w" type="week" value="2024-W01">
            <input id="bad" type="date" value="2024-1-5">
            "#,
        );
        let nid = doc.get_element_by_id("n").unwrap();
        assert_eq!(doc.as_element_mut(nid).unwrap().step_input_value(1, false), Ok(true));
        assert_eq!(doc.as_element(nid).unwrap().input_value, "9");
        doc.as_element_mut(nid).unwrap().assign_value("10".to_owned());
        assert_eq!(doc.as_element(nid).unwrap().input_value, "10");
        assert_eq!(doc.as_element_mut(nid).unwrap().step_input_value(2, false), Ok(false));
        assert_eq!(doc.as_element(nid).unwrap().input_value, "10");

        let did = doc.get_element_by_id("d").unwrap();
        assert_eq!(doc.as_element_mut(did).unwrap().step_input_value(1, false), Ok(true));
        assert_eq!(doc.as_element(did).unwrap().input_value, "2024-01-16");
        assert_eq!(doc.as_element(did).unwrap().value_as_number(), 1705363200000.0);

        let tid = doc.get_element_by_id("t").unwrap();
        assert_eq!(doc.as_element(tid).unwrap().input_value, "10:00:00.5");
        assert_eq!(doc.as_element_mut(tid).unwrap().step_input_value(1, false), Ok(true));
        assert_eq!(doc.as_element(tid).unwrap().input_value, "10:00:01.000");
        assert_eq!(doc.as_element(tid).unwrap().value_as_number(), 36001000.0);

        let dtid = doc.get_element_by_id("dt").unwrap();
        assert_eq!(doc.as_element(dtid).unwrap().input_value, "2024-01-15T10:00:00.5");

        let mid = doc.get_element_by_id("m").unwrap();
        assert_eq!(doc.as_element_mut(mid).unwrap().step_input_value(1, false), Ok(true));
        assert_eq!(doc.as_element(mid).unwrap().input_value, "2025-01");
        assert_eq!(doc.as_element(mid).unwrap().value_as_number(), 660.0);

        let wid = doc.get_element_by_id("w").unwrap();
        assert_eq!(doc.as_element_mut(wid).unwrap().step_input_value(1, false), Ok(true));
        assert_eq!(doc.as_element(wid).unwrap().input_value, "2024-W02");
        assert_eq!(doc.as_element(wid).unwrap().value_as_number(), 1704672000000.0);

        let bad = doc.get_element_by_id("bad").unwrap();
        assert_eq!(doc.as_element(bad).unwrap().input_value, "");
    }

    #[test]
    fn number_decimal_separator_large_step_and_time_seconds_follow_chrome() {
        // Chrome 159 measurements: probe_segments.txt, chrome_step_mismatch.txt,
        // probe_edge.py (1e+20 from stepUp) and the ru-RU keyboard probe.
        assert_eq!(format_decimal_number(1e20), "1e+20");
        assert_eq!(format_decimal_number(1.5e18), "1.5e+18");
        assert_eq!(format_decimal_number(1e18), "1e+18");
        assert_eq!(format_decimal_number(1e21), "1e+21");
        assert_eq!(format_decimal_number(-1e21), "-1e+21");
        assert_eq!(format_decimal_number(0.1), "0.1");
        assert_eq!(format_decimal_number(1e-7), "1e-7");
        assert_eq!(format_js_number(1e20), "100000000000000000000");

        let mut doc = parse_html(
            r#"
            <input id="ru" type="number">
            <input id="en" type="number">
            <input id="big1" type="number" step="1e20" value="0">
            <input id="big2" type="number" value="1e20">
            <input id="big2idl" type="number">
            <input id="tdef" type="time" value="10:20:30">
            <input id="t1" type="time" step="1" value="10:20:30">
            <input id="tfrac" type="time" step="0.5" value="10:00">
            "#,
        );
        let ru = doc.get_element_by_id("ru").unwrap();
        {
            let el = doc.as_element_mut(ru).unwrap();
            assert!(el.number_insert_char('1', true));
            assert!(!el.number_insert_char('.', true));
            assert_eq!(el.input_value, "1");
            assert!(el.number_insert_char(',', true));
            assert_eq!(el.input_value, "1.");
            assert_eq!(el.number_idl_value(), "1");
            assert_eq!(el.value_as_number(), 1.0);
            assert!(el.number_insert_char('5', true));
            assert_eq!(el.input_value, "1.5");
            assert_eq!(el.number_idl_value(), "1.5");
        }
        let en = doc.get_element_by_id("en").unwrap();
        {
            let el = doc.as_element_mut(en).unwrap();
            assert!(el.number_insert_char('1', false));
            assert!(!el.number_insert_char(',', false));
            assert!(el.number_insert_char('.', false));
            assert_eq!(el.number_idl_value(), "1");
            assert!(el.number_insert_char('5', false));
            assert_eq!(el.number_idl_value(), "1.5");
        }
        let big1 = doc.get_element_by_id("big1").unwrap();
        assert_eq!(
            doc.as_element_mut(big1).unwrap().step_input_value(1, false),
            Ok(true)
        );
        assert_eq!(doc.as_element(big1).unwrap().input_value, "1e+20");
        // Chrome 159 form-step-base-159-r1.out: the value content attribute is
        // the step base, so for `1e20` the base-minus-step check bails out and
        // the raw markup string is preserved. IDL assignment (no value attribute)
        // has step base 0 and serializes through Blink Decimal to `1e+20`.
        let big2 = doc.get_element_by_id("big2").unwrap();
        assert_eq!(
            doc.as_element_mut(big2).unwrap().step_input_value(1, false),
            Ok(false)
        );
        assert_eq!(doc.as_element(big2).unwrap().input_value, "1e20");
        let big2idl = doc.get_element_by_id("big2idl").unwrap();
        doc.as_element_mut(big2idl)
            .unwrap()
            .assign_value("1e20".to_owned());
        assert_eq!(
            doc.as_element_mut(big2idl).unwrap().step_input_value(1, false),
            Ok(true)
        );
        assert_eq!(doc.as_element(big2idl).unwrap().input_value, "1e+20");

        let tdef = doc.get_element_by_id("tdef").unwrap();
        {
            let el = doc.as_element_mut(tdef).unwrap();
            assert!(el.temporal_segment_move(true));
            assert!(el.temporal_segment_move(true));
            assert_eq!(el.temporal_segment_step(true), SegmentOutcome::ValueChanged);
            assert_eq!(el.input_value, "10:20:00");
        }
        let t1 = doc.get_element_by_id("t1").unwrap();
        {
            let el = doc.as_element_mut(t1).unwrap();
            assert!(el.temporal_segment_move(true));
            assert!(el.temporal_segment_move(true));
            assert_eq!(el.temporal_segment_step(true), SegmentOutcome::ValueChanged);
            assert_eq!(el.input_value, "10:20:31");
            assert_eq!(el.temporal_segment_step(false), SegmentOutcome::ValueChanged);
            assert_eq!(el.input_value, "10:20:30");
        }
        let tfrac = doc.get_element_by_id("tfrac").unwrap();
        {
            let el = doc.as_element_mut(tfrac).unwrap();
            assert!(el.temporal_segment_move(true));
            assert!(el.temporal_segment_move(true));
            assert_eq!(el.temporal_segment_step(true), SegmentOutcome::ValueChanged);
            assert_eq!(el.input_value, "10:00:01.000");
        }
    }

    #[test]
    fn number_selection_caret_and_forward_delete_match_chrome_159() {
        let mut doc = parse_html(
            r#"
            <input id="n" type="number" value="123">
            <input id="empty" type="number">
            "#,
        );
        let n = doc.get_element_by_id("n").unwrap();
        {
            let el = doc.as_element_mut(n).unwrap();
            // JS focus on a markup value puts Chrome's caret at the start.
            assert_eq!(el.selection_range(), 0..0);
            assert!(el.number_insert_char('4', false));
            assert_eq!(el.input_value, "4123");
            assert_eq!(el.selection, Some((1, 1)));
            assert!(el.number_insert_char('5', false));
            assert_eq!(el.input_value, "45123");

            // Ctrl+A selection replacement and deletion.
            el.selection = Some((0, el.input_value.len()));
            assert!(el.number_insert_char('4', false));
            assert_eq!(el.input_value, "4");
            assert_eq!(el.selection, Some((1, 1)));
            el.selection = Some((0, el.input_value.len()));
            assert!(el.number_backspace());
            assert_eq!(el.input_value, "");
            assert_eq!(el.selection, Some((0, 0)));
            el.input_value = "123".to_owned();
            el.selection = Some((0, 3));
            assert!(el.number_delete());
            assert_eq!(el.input_value, "");
            assert_eq!(el.selection, Some((0, 0)));

            // Caret insertion and forward/backward deletion in the middle.
            el.input_value = "123".to_owned();
            el.selection = Some((1, 1));
            assert!(el.number_insert_char('4', false));
            assert_eq!(el.input_value, "1423");
            assert_eq!(el.selection, Some((2, 2)));
            el.input_value = "123".to_owned();
            el.selection = Some((1, 1));
            assert!(el.number_backspace());
            assert_eq!(el.input_value, "23");
            assert_eq!(el.selection, Some((0, 0)));
            el.input_value = "123".to_owned();
            el.selection = Some((1, 1));
            assert!(el.number_delete());
            assert_eq!(el.input_value, "13");
            assert_eq!(el.selection, Some((1, 1)));
            el.input_value = "123".to_owned();
            el.selection = Some((1, 2));
            assert!(el.number_delete());
            assert_eq!(el.input_value, "13");
            el.input_value = "123".to_owned();
            el.selection = Some((1, 2));
            assert!(el.number_backspace());
            assert_eq!(el.input_value, "13");

            // Boundaries are no-ops (beforeinput is still dispatched by Tab).
            el.input_value = "123".to_owned();
            el.selection = Some((0, 0));
            assert!(!el.number_backspace());
            assert_eq!(el.input_value, "123");
            el.selection = Some((3, 3));
            assert!(!el.number_delete());
            assert_eq!(el.input_value, "123");

            // Invalid number buffers stay editable and report badInput.
            el.input_value.clear();
            el.bad_input = false;
            el.selection = Some((0, 0));
            assert!(el.number_insert_char('-', false));
            assert_eq!(el.input_value, "-");
            assert!(el.bad_input);
            assert!(el.number_insert_char('5', false));
            assert_eq!(el.input_value, "-5");
            assert!(!el.bad_input);
            el.input_value = "123".to_owned();
            el.selection = Some((1, 1));
            assert!(el.number_insert_char('-', false));
            assert_eq!(el.input_value, "1-23");
            assert!(el.bad_input);
            assert_eq!(el.number_idl_value(), "");
        }
        let empty = doc.get_element_by_id("empty").unwrap();
        {
            let el = doc.as_element_mut(empty).unwrap();
            assert!(number_typing_char('.', false));
            assert!(!number_typing_char(',', false));
            assert!(number_typing_char(',', true));
            assert!(!number_typing_char('a', false));
            // Chrome 159 ru-RU "empty + decimal": a leading separator is kept
            // as an invalid in-progress buffer until digits follow.
            assert!(el.number_insert_char('.', false));
            assert_eq!(el.input_value, ".");
            assert!(el.bad_input);
            assert!(el.number_insert_char('5', false));
            assert_eq!(el.input_value, ".5");
            assert!(!el.bad_input);
        }
    }

    #[test]
    fn temporal_all_empty_segments_clear_bad_input() {
        let mut doc = parse_html(
            r#"
            <input id="d" type="date" value="2024-01-15">
            <input id="t" type="time" value="12:30">
            <input id="empty" type="date">
            "#,
        );
        let d = doc.get_element_by_id("d").unwrap();
        {
            let el = doc.as_element_mut(d).unwrap();
            // Date order in the ru-RU locale model: day, month, year.
            assert_eq!(el.temporal_segment_clear(), SegmentOutcome::ValueChanged);
            assert_eq!(el.input_value, "");
            assert!(el.bad_input);
            assert!(el.temporal_segment_move(true));
            assert_eq!(el.temporal_segment_clear(), SegmentOutcome::StateOnly);
            assert!(el.bad_input);
            assert!(el.temporal_segment_move(true));
            assert_eq!(el.temporal_segment_clear(), SegmentOutcome::StateOnly);
            assert_eq!(el.input_value, "");
            assert!(!el.bad_input);
        }
        let t = doc.get_element_by_id("t").unwrap();
        {
            let el = doc.as_element_mut(t).unwrap();
            assert_eq!(el.temporal_segment_clear(), SegmentOutcome::ValueChanged);
            assert_eq!(el.input_value, "");
            assert!(el.bad_input);
            assert!(el.temporal_segment_move(true));
            assert_eq!(el.temporal_segment_clear(), SegmentOutcome::StateOnly);
            assert_eq!(el.input_value, "");
            assert!(!el.bad_input);
        }
        let empty = doc.get_element_by_id("empty").unwrap();
        {
            let el = doc.as_element_mut(empty).unwrap();
            assert_eq!(el.temporal_segment_clear(), SegmentOutcome::Unchanged);
            assert_eq!(el.input_value, "");
            assert!(!el.bad_input);
            // Empty ArrowUp sets badInput; Backspace/Delete clears it again.
            assert_eq!(el.temporal_segment_step(true), SegmentOutcome::StateOnly);
            assert!(el.bad_input);
            assert_eq!(el.temporal_segment_clear(), SegmentOutcome::StateOnly);
            assert!(!el.bad_input);
        }
    }

    #[test]
    fn temporal_display_shows_partial_segments_and_active_range() {
        let mut doc = parse_html(
            r#"
            <input id="d" type="date">
            <input id="v" type="date" value="2024-01-15">
            <input id="t" type="time">
            <input id="m" type="month" value="2024-02">
            <input id="w" type="week" value="2024-W01">
            "#,
        );
        let d = doc.get_element_by_id("d").unwrap();
        {
            let el = doc.as_element_mut(d).unwrap();
            // Chrome 159 shows the date mask and active segment when focused.
            assert_eq!(el.temporal_display(false), None);
            assert_eq!(
                el.temporal_display(true),
                Some(("yyyy-mm-dd".to_owned(), Some(8..10)))
            );
            assert_eq!(el.temporal_segment_input('1'), SegmentOutcome::StateOnly);
            assert_eq!(el.input_value, "");
            assert!(el.bad_input);
            assert_eq!(
                el.temporal_display(false),
                Some(("yyyy-mm-01".to_owned(), Some(8..10)))
            );
            assert!(el.temporal_segment_move(true));
            assert_eq!(
                el.temporal_display(false),
                Some(("yyyy-mm-01".to_owned(), Some(5..7)))
            );
        }
        let v = doc.get_element_by_id("v").unwrap();
        {
            let el = doc.as_element_mut(v).unwrap();
            // Deleting one segment clears IDL value but keeps the others.
            assert_eq!(el.temporal_segment_clear(), SegmentOutcome::ValueChanged);
            assert_eq!(el.input_value, "");
            assert!(el.bad_input);
            assert_eq!(
                el.temporal_display(false),
                Some(("2024-01-dd".to_owned(), Some(8..10)))
            );
            el.assign_value("2024-01-15".to_owned());
            assert_eq!(el.temporal_display(false), None);
            assert_eq!(
                el.temporal_display(true),
                Some(("2024-01-15".to_owned(), Some(8..10)))
            );
        }
        let t = doc.get_element_by_id("t").unwrap();
        {
            let el = doc.as_element_mut(t).unwrap();
            assert_eq!(el.temporal_segment_input('1'), SegmentOutcome::StateOnly);
            assert_eq!(el.input_value, "");
            assert_eq!(
                el.temporal_display(false),
                Some(("01:mm".to_owned(), Some(0..2)))
            );
        }
        let m = doc.get_element_by_id("m").unwrap();
        {
            let el = doc.as_element(m).unwrap();
            assert_eq!(
                el.temporal_display(true),
                Some(("2024-02".to_owned(), Some(5..7)))
            );
        }
        let w = doc.get_element_by_id("w").unwrap();
        {
            let el = doc.as_element(w).unwrap();
            assert_eq!(
                el.temporal_display(true),
                Some(("2024-W01".to_owned(), Some(6..8)))
            );
        }
    }

    #[test]
    fn cloned_number_uses_idl_value_and_replace_range_refreshes_bad_input() {
        let mut doc = parse_html(
            r#"
            <input id="bad" type="number">
            <input id="dot" type="number">
            <input id="cut" type="number">
            "#,
        );
        let bad = doc.get_element_by_id("bad").unwrap();
        {
            let el = doc.as_element_mut(bad).unwrap();
            assert!(el.number_insert_char('1', false));
            assert!(el.number_insert_char('e', false));
            assert_eq!(el.input_value, "1e");
            assert!(el.bad_input);
        }
        // Chrome 159 cloneNode copies the exposed value "", not the raw `1e`
        // edit buffer, and drops the badInput flag.
        let cloned = doc.clone_node(bad, false);
        {
            let el = doc.as_element(cloned).unwrap();
            assert_eq!(el.input_value, "");
            assert_eq!(el.number_idl_value(), "");
            assert!(!el.bad_input);
        }
        let dot = doc.get_element_by_id("dot").unwrap();
        {
            let el = doc.as_element_mut(dot).unwrap();
            assert!(el.number_insert_char('5', false));
            assert!(el.number_insert_char('.', false));
            assert_eq!(el.input_value, "5.");
            assert_eq!(el.number_idl_value(), "5");
        }
        let cloned = doc.clone_node(dot, false);
        {
            let el = doc.as_element(cloned).unwrap();
            assert_eq!(el.input_value, "5");
            assert_eq!(el.number_idl_value(), "5");
            assert!(!el.bad_input);
        }
        let cut = doc.get_element_by_id("cut").unwrap();
        {
            let el = doc.as_element_mut(cut).unwrap();
            assert!(el.number_insert_char('1', false));
            assert!(el.number_insert_char('e', false));
            assert!(el.bad_input);
            el.selection = Some((0, 2));
            // Common replace_range path used by clipboard cut (editing.rs)
            // must recompute number badInput (Chrome 159 Ctrl+X).
            el.replace_range(0..2, "");
            assert_eq!(el.input_value, "");
            assert!(!el.bad_input);
            assert_eq!(el.number_idl_value(), "");
        }
    }

    #[test]
    fn temporal_partial_edit_dirty_flag_matches_chrome_159() {
        let mut doc = parse_html(
            r#"
            <input id="d" type="date">
            <input id="t" type="date" value="2024-01-15">
            "#,
        );
        let d = doc.get_element_by_id("d").unwrap();
        {
            let el = doc.as_element_mut(d).unwrap();
            assert_eq!(el.temporal_segment_input('1'), SegmentOutcome::StateOnly);
            assert_eq!(el.input_value, "");
            assert!(el.bad_input);
            // Chrome 159 codex510_159: typing only a partial segment into an
            // empty date leaves valueDirty false, so defaultValue replaces it.
            assert!(!el.dirty_value);
        }
        doc.set_attribute(d, "value", "2024-01-15");
        {
            let el = doc.as_element(d).unwrap();
            assert_eq!(el.input_value, "2024-01-15");
            assert!(!el.bad_input);
            assert_eq!(el.temporal_display(false), None);
        }

        let t = doc.get_element_by_id("t").unwrap();
        {
            let el = doc.as_element_mut(t).unwrap();
            assert_eq!(el.temporal_segment_clear(), SegmentOutcome::ValueChanged);
            assert_eq!(el.input_value, "");
            assert!(el.bad_input);
            assert!(el.dirty_value);
        }
        doc.set_attribute(t, "value", "2025-02-16");
        {
            let el = doc.as_element(t).unwrap();
            assert_eq!(el.input_value, "");
            assert!(el.bad_input);
            assert_eq!(el.get_attr("value"), Some("2025-02-16"));
        }
    }

    #[test]
    fn dirty_number_buffer_survives_default_sync_and_type_change() {
        let mut doc = parse_html(
            r#"
            <input id="n" type="number">
            <input id="valid" type="number">
            <input id="removed" type="number" value="7">
            <input id="to_text" type="number">
            <input id="to_date" type="number">
            <input id="from_text" type="text" value="abc">
            <input id="fresh" type="number">
            <input id="already_bad" type="number" value="1e">
            "#,
        );
        let n = doc.get_element_by_id("n").unwrap();
        {
            let el = doc.as_element_mut(n).unwrap();
            assert!(el.number_insert_char('1', false));
            assert!(el.number_insert_char('e', false));
            assert_eq!(el.input_value, "1e");
            assert!(el.bad_input);
        }
        doc.set_attribute(n, "value", "42");
        {
            let el = doc.as_element(n).unwrap();
            assert_eq!(el.input_value, "1e");
            assert!(el.bad_input);
            assert!(el.dirty_value);
            assert_eq!(el.get_attr("value"), Some("42"));
        }
        doc.remove_attribute(n, "value");
        {
            let el = doc.as_element_mut(n).unwrap();
            assert_eq!(el.input_value, "1e");
            assert!(el.bad_input);
            assert!(el.number_insert_char('3', false));
            assert_eq!(el.input_value, "1e3");
            assert!(!el.bad_input);
        }

        let valid = doc.get_element_by_id("valid").unwrap();
        {
            let el = doc.as_element_mut(valid).unwrap();
            assert!(el.number_insert_char('5', false));
        }
        doc.set_attribute(valid, "value", "42");
        {
            let el = doc.as_element(valid).unwrap();
            assert_eq!(el.input_value, "5");
            assert!(!el.bad_input);
        }

        let removed = doc.get_element_by_id("removed").unwrap();
        {
            let el = doc.as_element_mut(removed).unwrap();
            el.selection = Some((1, 1));
            assert!(el.number_insert_char('e', false));
            assert!(el.bad_input);
        }
        doc.remove_attribute(removed, "value");
        {
            let el = doc.as_element(removed).unwrap();
            assert_eq!(el.input_value, "7e");
            assert!(el.bad_input);
        }

        let to_text = doc.get_element_by_id("to_text").unwrap();
        {
            let el = doc.as_element_mut(to_text).unwrap();
            assert!(el.number_insert_char('5', false));
            assert!(el.number_insert_char('e', false));
            assert!(el.bad_input);
        }
        // Chrome 159: the invalid number buffer is exposed as "" to the new type.
        doc.set_attribute(to_text, "type", "text");
        {
            let el = doc.as_element(to_text).unwrap();
            assert_eq!(el.input_value, "");
            assert!(!el.bad_input);
        }

        let to_date = doc.get_element_by_id("to_date").unwrap();
        {
            let el = doc.as_element_mut(to_date).unwrap();
            assert!(el.number_insert_char('5', false));
        }
        doc.set_attribute(to_date, "type", "date");
        assert_eq!(doc.as_element(to_date).unwrap().input_value, "");
        assert!(!doc.as_element(to_date).unwrap().bad_input);

        let from_text = doc.get_element_by_id("from_text").unwrap();
        doc.set_attribute(from_text, "type", "number");
        assert_eq!(doc.as_element(from_text).unwrap().input_value, "");
        assert!(!doc.as_element(from_text).unwrap().bad_input);

        let fresh = doc.get_element_by_id("fresh").unwrap();
        doc.set_attribute(fresh, "value", "1e");
        assert_eq!(doc.as_element(fresh).unwrap().input_value, "");
        doc.set_attribute(fresh, "value", "5");
        assert_eq!(doc.as_element(fresh).unwrap().input_value, "5");

        let already_bad = doc.get_element_by_id("already_bad").unwrap();
        assert_eq!(doc.as_element(already_bad).unwrap().input_value, "");
        assert!(!doc.as_element(already_bad).unwrap().bad_input);
    }

    fn number_step_probe_case(source: &str, kind: &str) -> (String, String, bool, bool) {
        let html = match kind {
            "markup" => format!("<input id=\"i\" type=\"number\" value=\"{source}\">"),
            "attr" | "idl" => "<input id=\"i\" type=\"number\">".to_owned(),
            "min0" => format!("<input id=\"i\" type=\"number\" min=\"0\" value=\"{source}\">"),
            "max" => {
                format!("<input id=\"i\" type=\"number\" max=\"{source}\" value=\"{source}\">")
            }
            _ => unreachable!(),
        };
        let mut doc = parse_html(&html);
        let id = doc.get_element_by_id("i").unwrap();
        match kind {
            "attr" => doc.set_attribute(id, "value", source),
            "idl" => doc
                .as_element_mut(id)
                .unwrap()
                .assign_value(source.to_owned()),
            _ => {}
        }
        let before = doc.as_element(id).unwrap().input_value.clone();
        let changed = doc
            .as_element_mut(id)
            .unwrap()
            .step_input_value(1, false)
            .unwrap();
        let el = doc.as_element(id).unwrap();
        let mismatch = el.numeric_step_mismatch(el.value_as_number());
        (before, el.input_value.clone(), changed, mismatch)
    }

    #[test]
    fn number_step_base_and_decimal_precision_match_chrome_159() {
        // All numeric rows from Chrome 159 editing-probe/form_step_base_159.py,
        // saved as form-step-base-159-r1.out. Columns:
        // (src, markup, attr, idl, min0, max).
        let rows = [
            ("1e20", "1e20", "1e20", "1e+20", "1e+20", "1e20"),
            ("1e+20", "1e+20", "1e+20", "1e+20", "1e+20", "1e+20"),
            ("1e21", "1e21", "1e21", "1e+21", "1e+21", "1e21"),
            ("1e18", "1e18", "1e18", "1e+18", "1e+18", "1e18"),
            (
                "1e17",
                "100000000000000001",
                "100000000000000001",
                "100000000000000001",
                "100000000000000001",
                "1e+17",
            ),
            (
                "1e16",
                "10000000000000001",
                "10000000000000001",
                "10000000000000001",
                "10000000000000001",
                "1e+16",
            ),
            (
                "1e15",
                "1000000000000001",
                "1000000000000001",
                "1000000000000001",
                "1000000000000001",
                "1e+15",
            ),
            ("1e308", "1e308", "1e308", "1e+308", "1e+308", "1e308"),
            ("-1e20", "-1e20", "-1e20", "-1e+20", "0", "-1e20"),
        ];
        for (source, markup, attr, idl, min0, max) in rows {
            for (kind, expected) in [
                ("markup", markup),
                ("attr", attr),
                ("idl", idl),
                ("min0", min0),
                ("max", max),
            ] {
                let (before, after, _changed, mismatch) = number_step_probe_case(source, kind);
                assert_eq!(before, source, "{source} {kind} before");
                assert_eq!(after, expected, "{source} {kind} after");
                assert!(!mismatch, "{source} {kind} stepMismatch");
            }
        }
    }

    #[test]
    fn value_attribute_change_remaps_selection_utf16() {
        // Chrome 159: selection offsets are UTF-16 code units and survive a
        // clean value-attribute update even when UTF-8 byte lengths change.
        let mut doc = parse_html(r#"<input id="s" value="abcd">"#);
        let id = doc.get_element_by_id("s").unwrap();
        {
            let el = doc.as_element_mut(id).unwrap();
            el.set_selection_utf16(2, 3, true);
            el.selection_backward = true;
        }
        doc.set_attribute(id, "value", "éabc");
        let el = doc.as_element(id).unwrap();
        assert_eq!(el.input_value, "éabc");
        assert_eq!(el.selection_utf16(), (2, 3));
        assert!(el.selection_backward);
        let (anchor, caret) = el.selection_ends();
        assert!(anchor > caret, "backward selection direction must survive");

        // Offsets clamp to the new UTF-16 length.
        let mut doc = parse_html(r#"<input id="s" value="abcd">"#);
        let id = doc.get_element_by_id("s").unwrap();
        doc.as_element_mut(id).unwrap().set_selection_utf16(3, 4, false);
        doc.set_attribute(id, "value", "é");
        let el = doc.as_element(id).unwrap();
        assert_eq!(el.selection_utf16(), (1, 1));
        assert!(!el.selection_backward);
    }

    #[test]
    fn html_floating_point_parsing_for_progress_and_meter_matches_chrome_159() {
        let cases: &[(&str, f64, f64, f64)] = &[
            ("0.5foo", 0.5, 0.5, 0.5),
            (" 0.5foo", 0.5, 0.5, 0.5),
            ("+0.5foo", 0.5, 0.5, 0.5),
            (".5foo", 0.5, 0.5, 0.5),
            ("+.5foo", 0.5, 0.5, 0.5),
            ("-.5foo", 0.0, 1.0, -0.5),
            ("1e2foo", 100.0, 100.0, 100.0),
            ("1e+2foo", 100.0, 100.0, 100.0),
            ("1e-2foo", 0.01, 0.01, 0.01),
            ("1efoo", 1.0, 1.0, 1.0),
            ("1e+foo", 1.0, 1.0, 1.0),
            ("1.foo", 1.0, 1.0, 1.0),
            ("0.5e", 0.5, 0.5, 0.5),
            ("0.5E", 0.5, 0.5, 0.5),
            ("0.5e-", 0.5, 0.5, 0.5),
            ("0.5e+1.5", 5.0, 5.0, 5.0),
            ("\t\n\r\x0c 0.5", 0.5, 0.5, 0.5),
            ("\u{00a0}0.5", 0.0, 1.0, 0.0),
            ("\u{000b}0.5", 0.0, 1.0, 0.0),
            ("Infinity", 0.0, 1.0, 0.0),
            ("NaN", 0.0, 1.0, 0.0),
            ("1e999", 0.0, 1.0, 0.0),
            ("-1e999", 0.0, 1.0, 0.0),
            ("", 0.0, 1.0, 0.0),
            ("foo", 0.0, 1.0, 0.0),
            ("0x10", 0.0, 1.0, 0.0),
            ("-0.5foo", 0.0, 1.0, -0.5),
            ("+foo", 0.0, 1.0, 0.0),
            ("-foo", 0.0, 1.0, 0.0),
            (".foo", 0.0, 1.0, 0.0),
            ("  .5e2x", 50.0, 50.0, 50.0),
            ("0.5e-2x", 0.005, 0.005, 0.005),
        ];
        for &(raw, exp_pv, exp_pmax, exp_mv) in cases {
            let mut doc = parse_html(
                r#"<progress id="p" max="1000"></progress><meter id="m" min="-10" max="1000"></meter>"#,
            );
            let p_id = doc.get_element_by_id("p").unwrap();
            let m_id = doc.get_element_by_id("m").unwrap();
            doc.set_attribute(p_id, "value", raw);
            assert_eq!(
                doc.as_element(p_id).unwrap().progress_value(),
                exp_pv,
                "progress value for {raw:?}"
            );
            doc.set_attribute(p_id, "max", raw);
            assert_eq!(
                doc.as_element(p_id).unwrap().progress_max(),
                exp_pmax,
                "progress max for {raw:?}"
            );
            doc.set_attribute(m_id, "value", raw);
            assert_eq!(
                doc.as_element(m_id).unwrap().meter_spec().value,
                exp_mv,
                "meter value for {raw:?}"
            );
        }
    }

    #[test]
    fn partial_temporal_digit_edit_reports_state_only() {
        let mut doc = parse_html(r#"<input id="d" type="date">"#);
        let id = doc.get_element_by_id("d").unwrap();
        let el = doc.as_element_mut(id).unwrap();
        assert_eq!(el.temporal_segment_input('1'), SegmentOutcome::StateOnly);
        assert_eq!(el.segment_fields[F_DAY], 1);
        assert_eq!(el.input_segment, 0);
        assert_eq!(el.temporal_segment_input('2'), SegmentOutcome::StateOnly);
        assert_eq!(el.segment_fields[F_DAY], 12);
        assert_eq!(el.input_segment, 1);
        assert!(el.input_value.is_empty());
        assert!(el.bad_input);
    }

    #[test]
    fn select_temporal_segment_at_display_offset_maps_date_and_time_fields() {
        let mut doc = parse_html(
            r#"<input id="d" type="date" value="2024-01-15"><input id="t" type="time" step="0.001" value="12:34:56.123">"#,
        );
        let d = doc.get_element_by_id("d").unwrap();
        let el = doc.as_element_mut(d).unwrap();
        assert!(el.select_temporal_segment_at_display_offset(1, true));
        assert_eq!(el.temporal_field_at(TemporalKind::Date, el.input_segment as usize), Some(F_YEAR));
        assert_eq!(el.temporal_segment_step(true), SegmentOutcome::ValueChanged);
        assert_eq!(el.input_value, "2025-01-15");
        assert!(el.select_temporal_segment_at_display_offset(6, true));
        assert_eq!(el.temporal_field_at(TemporalKind::Date, el.input_segment as usize), Some(F_MONTH));
        assert!(el.select_temporal_segment_at_display_offset(9, true));
        assert_eq!(el.temporal_field_at(TemporalKind::Date, el.input_segment as usize), Some(F_DAY));

        let t = doc.get_element_by_id("t").unwrap();
        let el = doc.as_element_mut(t).unwrap();
        assert!(el.select_temporal_segment_at_display_offset(10, true));
        assert_eq!(el.temporal_field_at(TemporalKind::Time, el.input_segment as usize), Some(F_MS));
    }

    #[test]
    fn number_step_mismatch_above_2p24_matches_chrome_159() {
        let cases = [
            ("0", "1", "16777216.5", true),
            ("0", "1", "16777216", false),
            ("0", "1", "4503599627370496.5", true),
            ("0", "2", "9007199254740991", true),
            ("0", "3", "10000000000000000", true),
            ("0", "3", "100000000000000000", false),
        ];
        for (min, step, val, expected) in cases {
            let doc = parse_html(&format!(
                r#"<input id="n" type="number" min="{min}" step="{step}" value="{val}">"#
            ));
            let n = doc.get_element_by_id("n").unwrap();
            let el = doc.as_element(n).unwrap();
            assert_eq!(
                el.numeric_step_mismatch_str(val),
                expected,
                "min={min} step={step} val={val}"
            );
        }
    }

    #[test]
    fn temporal_milliseconds_navigation_step_clear_and_input_match_chrome_159() {
        // time step=0.001
        let mut doc = parse_html(
            r#"<input id="t1" type="time" step="0.001" value="12:34:56.123">
               <input id="t2" type="time" step="0.1" value="12:34:56.123">
               <input id="dt" type="datetime-local" step="0.001" value="2024-01-15T12:34:56.123">"#,
        );
        let t1 = doc.get_element_by_id("t1").unwrap();
        let el = doc.as_element_mut(t1).unwrap();
        assert_eq!(el.temporal_segment_count(), 4);
        for _ in 0..3 {
            assert!(el.temporal_segment_move(true));
        }
        assert_eq!(el.temporal_segment_step(true), SegmentOutcome::ValueChanged);
        assert_eq!((el.input_value.as_str(), el.bad_input), ("12:34:56.124", false));
        assert_eq!(el.temporal_segment_clear(), SegmentOutcome::ValueChanged);
        assert_eq!((el.input_value.as_str(), el.bad_input), ("12:34:56", false));
        for ch in "456".chars() {
            assert_eq!(el.temporal_segment_input(ch), SegmentOutcome::ValueChanged);
        }
        assert_eq!((el.input_value.as_str(), el.bad_input), ("12:34:56.456", false));

        // time step=0.1
        let t2 = doc.get_element_by_id("t2").unwrap();
        let el = doc.as_element_mut(t2).unwrap();
        for _ in 0..3 {
            assert!(el.temporal_segment_move(true));
        }
        assert_eq!(el.temporal_segment_step(true), SegmentOutcome::ValueChanged);
        assert_eq!(el.input_value, "12:34:56.223");
        assert_eq!(el.temporal_segment_step(false), SegmentOutcome::ValueChanged);
        assert_eq!(el.input_value, "12:34:56.123");

        // datetime-local step=0.001
        let dt = doc.get_element_by_id("dt").unwrap();
        let el = doc.as_element_mut(dt).unwrap();
        assert_eq!(el.temporal_segment_count(), 7);
        for _ in 0..6 {
            assert!(el.temporal_segment_move(true));
        }
        assert_eq!(el.temporal_segment_step(true), SegmentOutcome::ValueChanged);
        assert_eq!(el.input_value, "2024-01-15T12:34:56.124");
        assert_eq!(el.temporal_segment_clear(), SegmentOutcome::ValueChanged);
        assert_eq!((el.input_value.as_str(), el.bad_input), ("2024-01-15T12:34:56", false));
        assert_eq!(el.temporal_segment_input('0'), SegmentOutcome::StateOnly);
        assert_eq!(el.temporal_segment_input('0'), SegmentOutcome::Unchanged);
        assert_eq!(el.temporal_segment_input('7'), SegmentOutcome::ValueChanged);
        assert_eq!((el.input_value.as_str(), el.bad_input), ("2024-01-15T12:34:56.007", false));
    }

    #[test]
    fn number_insert_decimal_before_exponent_and_exponent_after_decimal_match_chrome_159() {
        let mut doc = parse_html(
            r#"<input id="a" type="number" value="12e3">
               <input id="b" type="number" value="12e3">
               <input id="c" type="number" value="12e3">
               <input id="d" type="number" value="12e3">
               <input id="e" type="number" value="12e3">
               <input id="f" type="number" value="1.2e3">
               <input id="g" type="number" value="12e3">
               <input id="h" type="number" value="12.3">"#,
        );
        // Caret 1|2 in 12e3 -> 1.2e3
        let el = doc.as_element_mut(doc.get_element_by_id("a").unwrap()).unwrap();
        el.selection = Some((1, 1));
        assert!(el.number_insert_char('.', false));
        assert_eq!((el.input_value.as_str(), el.bad_input), ("1.2e3", false));

        // Caret |12 in 12e3 -> .12e3
        let el = doc.as_element_mut(doc.get_element_by_id("b").unwrap()).unwrap();
        el.selection = Some((0, 0));
        assert!(el.number_insert_char('.', false));
        assert_eq!((el.input_value.as_str(), el.bad_input), (".12e3", false));

        // Caret 12|e3 in 12e3 -> 12.e3
        let el = doc.as_element_mut(doc.get_element_by_id("c").unwrap()).unwrap();
        el.selection = Some((2, 2));
        assert!(el.number_insert_char('.', false));
        assert_eq!((el.input_value.as_str(), el.bad_input), ("12.e3", false));

        // Caret 12e|3 and 12e3| reject '.'
        let el = doc.as_element_mut(doc.get_element_by_id("d").unwrap()).unwrap();
        el.selection = Some((3, 3));
        assert!(!el.number_insert_char('.', false));
        assert_eq!(el.input_value, "12e3");

        let el = doc.as_element_mut(doc.get_element_by_id("e").unwrap()).unwrap();
        el.selection = Some((4, 4));
        assert!(!el.number_insert_char('.', false));
        assert_eq!(el.input_value, "12e3");

        // Existing decimal rejects a second '.' even before exponent
        let el = doc.as_element_mut(doc.get_element_by_id("f").unwrap()).unwrap();
        el.selection = Some((0, 0));
        assert!(!el.number_insert_char('.', false));
        assert_eq!(el.input_value, "1.2e3");

        // Replacing [e3] with '.' yields "12." (valid trailing dot, IDL "12" or bad_input=false)
        let el = doc.as_element_mut(doc.get_element_by_id("g").unwrap()).unwrap();
        el.selection = Some((2, 4));
        assert!(el.number_insert_char('.', false));
        assert_eq!(el.input_value, "12.");

        // Existing decimal rejects 'e' before '.', accepts 'e' after '.'
        let el = doc.as_element_mut(doc.get_element_by_id("h").unwrap()).unwrap();
        el.selection = Some((1, 1));
        assert!(!el.number_insert_char('e', false));
        assert_eq!(el.input_value, "12.3");
        el.selection = Some((2, 2));
        assert!(!el.number_insert_char('e', false));
        assert_eq!(el.input_value, "12.3");
        el.selection = Some((4, 4));
        assert!(el.number_insert_char('e', false));
        assert_eq!((el.input_value.as_str(), el.bad_input), ("12.3e", true));
    }

    #[test]
    fn temporal_display_renders_absent_precision_segments_and_maps_offsets() {
        let mut doc = parse_html(
            r#"<input id="t" type="time" step="0.001" value="12:34">
               <input id="ts" type="time" step="1" value="12:34">
               <input id="dt" type="datetime-local" step="0.001" value="2024-01-15T12:34">
               <input id="tc" type="time" step="0.001" value="12:34:56.123">"#,
        );
        let el = doc.as_element_mut(doc.get_element_by_id("t").unwrap()).unwrap();
        assert_eq!(
            el.temporal_display(true),
            Some(("12:34:ss.sss".to_owned(), Some(0..2)))
        );
        assert!(el.temporal_segment_move(true));
        assert!(el.temporal_segment_move(true));
        assert_eq!(
            el.temporal_display(true),
            Some(("12:34:ss.sss".to_owned(), Some(6..8)))
        );
        assert!(el.temporal_segment_move(true));
        assert_eq!(
            el.temporal_display(true),
            Some(("12:34:ss.sss".to_owned(), Some(9..12)))
        );
        assert!(el.select_temporal_segment_at_display_offset(7, true));
        assert_eq!(
            el.temporal_field_at(TemporalKind::Time, el.input_segment as usize),
            Some(F_SECOND)
        );
        assert!(el.select_temporal_segment_at_display_offset(10, true));
        assert_eq!(
            el.temporal_field_at(TemporalKind::Time, el.input_segment as usize),
            Some(F_MS)
        );
        assert_eq!(el.temporal_segment_input('5'), SegmentOutcome::ValueChanged);
        assert_eq!(
            (el.input_value.as_str(), el.bad_input),
            ("12:34:00.005", false)
        );

        let el = doc.as_element_mut(doc.get_element_by_id("ts").unwrap()).unwrap();
        assert_eq!(
            el.temporal_display(true),
            Some(("12:34:ss".to_owned(), Some(0..2)))
        );
        assert!(el.temporal_segment_move(true));
        assert!(el.temporal_segment_move(true));
        assert_eq!(
            el.temporal_display(true),
            Some(("12:34:ss".to_owned(), Some(6..8)))
        );

        let el = doc.as_element_mut(doc.get_element_by_id("dt").unwrap()).unwrap();
        assert_eq!(
            el.temporal_display(true),
            Some(("2024-01-15T12:34:ss.sss".to_owned(), Some(8..10)))
        );
        for _ in 0..5 {
            assert!(el.temporal_segment_move(true));
        }
        assert_eq!(
            el.temporal_field_at(TemporalKind::DateTimeLocal, el.input_segment as usize),
            Some(F_SECOND)
        );
        assert_eq!(
            el.temporal_display(true),
            Some(("2024-01-15T12:34:ss.sss".to_owned(), Some(17..19)))
        );
        assert!(el.temporal_segment_move(true));
        assert_eq!(
            el.temporal_display(true),
            Some(("2024-01-15T12:34:ss.sss".to_owned(), Some(20..23)))
        );

        let el = doc.as_element_mut(doc.get_element_by_id("tc").unwrap()).unwrap();
        for _ in 0..3 {
            assert!(el.temporal_segment_move(true));
        }
        assert_eq!(el.temporal_segment_clear(), SegmentOutcome::ValueChanged);
        assert_eq!(el.input_value, "12:34:56");
        assert_eq!(
            el.temporal_display(true),
            Some(("12:34:56.sss".to_owned(), Some(9..12)))
        );
    }

    #[test]
    fn temporal_large_and_oversized_steps_match_chrome_159() {
        let cases = [
            (
                r#"<input id="x" type="datetime-local" step="10000000000">"#,
                "1970-01-01T00:00",
                1,
                "2286-11-20T17:46:40",
            ),
            (
                r#"<input id="x" type="datetime-local" step="10000000000">"#,
                "1970-01-01T00:00",
                -1,
                "1653-02-10T06:13:20",
            ),
            (
                r#"<input id="x" type="datetime-local" step="10000000000">"#,
                "2000-01-01T00:00",
                1,
                "2286-11-20T17:46:40",
            ),
            (
                r#"<input id="x" type="datetime-local" step="10000000000">"#,
                "2000-01-01T00:00",
                -1,
                "1970-01-01T00:00",
            ),
            (
                r#"<input id="x" type="datetime-local" step="1e12">"#,
                "1970-01-01T00:00",
                1,
                "33658-09-27T01:46:40",
            ),
            (
                r#"<input id="x" type="datetime-local" step="8640000000000">"#,
                "1970-01-01T00:00",
                1,
                "275760-09-13T00:00",
            ),
            (
                r#"<input id="x" type="datetime-local" min="0001-01-01T00:00" step="8702135596800">"#,
                "0001-01-01T00:00",
                1,
                "275760-09-13T00:00",
            ),
            (
                r#"<input id="x" type="datetime-local" step="1e20">"#,
                "1970-01-01T00:00",
                1,
                "1970-01-01T00:00",
            ),
            (
                r#"<input id="x" type="datetime-local" step="1e20">"#,
                "2000-01-01T00:00",
                1,
                "1970-01-01T00:00",
            ),
            (
                r#"<input id="x" type="datetime-local" step="1e20">"#,
                "2000-01-01T00:00",
                -1,
                "1970-01-01T00:00",
            ),
            (
                r#"<input id="x" type="date" step="1000000">"#,
                "1970-01-01",
                1,
                "4707-11-29",
            ),
            (
                r#"<input id="x" type="date" step="100000000">"#,
                "1970-01-01",
                1,
                "275760-09-13",
            ),
            (
                r#"<input id="x" type="time" step="100000">"#,
                "00:00",
                1,
                "00:00:00",
            ),
            (
                r#"<input id="x" type="time" step="1e20">"#,
                "00:00",
                1,
                "00:00",
            ),
        ];
        for (html, value, delta, expected) in cases {
            let mut doc = parse_html(html);
            let el = doc.as_element_mut(doc.get_element_by_id("x").unwrap()).unwrap();
            el.assign_value(value.to_owned());
            let _ = el.step_input_value(delta, false).unwrap();
            assert_eq!(el.input_value, expected, "{html} value={value} delta={delta}");
        }
    }

    #[test]
    fn decimal_alignment_with_trailing_zeros_matches_chrome_159() {
        let cases = [
            ("0", "1", "1.000000000000000000", false, "2", "0"),
            ("0", "1", "1.000000000000000000000000", false, "2", "0"),
            ("0", "1000000000000000000", "1e18", false, "2e+18", "0"),
            ("0", "1e18", "1000000000000000000", false, "2e+18", "0"),
            ("0", "1e5", "1.000000000000000000", false, "100001", "99999"),
            (
                "0",
                "100000000000000000",
                "1.00000000000000000",
                false,
                "100000000000000001",
                "1e+17",
            ),
            ("0", "1.5", "1.000000000000000000", true, "2", "1"),
        ];
        for (min, val, step, expected_mm, expected_up, expected_down) in cases {
            let html = format!(
                r#"<input id="n" type="number" min="{min}" step="{step}" value="{val}">"#
            );
            let mut doc_up = parse_html(&html);
            let el_up = doc_up.as_element_mut(doc_up.get_element_by_id("n").unwrap()).unwrap();
            assert_eq!(
                el_up.numeric_step_mismatch_str(val),
                expected_mm,
                "mm min={min} step={step} val={val}"
            );
            let _ = el_up.step_input_value(1, false).unwrap();
            assert_eq!(el_up.input_value, expected_up, "up min={min} step={step} val={val}");

            let mut doc_down = parse_html(&html);
            let el_down = doc_down.as_element_mut(doc_down.get_element_by_id("n").unwrap()).unwrap();
            let _ = el_down.step_input_value(-1, false).unwrap();
            assert_eq!(el_down.input_value, expected_down, "down min={min} step={step} val={val}");
        }
    }

    #[test]
    fn replace_range_clears_temporal_segment_state() {
        let mut doc = parse_html(
            r#"<input id="d" type="date" value="2024-01-15">
               <input id="p" type="date" value="2024-01-15">"#,
        );
        let el = doc.as_element_mut(doc.get_element_by_id("d").unwrap()).unwrap();
        assert_eq!(el.temporal_segment_step(true), SegmentOutcome::ValueChanged);
        assert_eq!(el.input_value, "2024-01-16");
        el.replace_range(0..10, "");
        assert_eq!((el.input_value.as_str(), el.bad_input), ("", false));
        assert_eq!(el.temporal_display(false), None);
        assert_eq!(
            el.temporal_display(true),
            Some(("yyyy-mm-dd".to_owned(), Some(8..10)))
        );
        assert_eq!(el.temporal_segment_step(true), SegmentOutcome::StateOnly);
        assert_eq!(el.input_value, "");

        let el = doc.as_element_mut(doc.get_element_by_id("p").unwrap()).unwrap();
        assert_eq!(el.temporal_segment_step(true), SegmentOutcome::ValueChanged);
        el.replace_range(0..4, "");
        assert_eq!((el.input_value.as_str(), el.bad_input), ("", false));
        assert_eq!(el.temporal_display(false), None);
    }

    #[test]
    fn temporal_min_precision_enables_seconds_and_milliseconds_like_chrome_159() {
        // Chrome 159.0.8154.113 widths: time without seconds=74, seconds=98,
        // seconds+ms=129. Only `min` (not `max` or cleared `value` attr) adds
        // precision segments; `step="any"` keeps them.
        let doc = parse_html(
            r#"
            <input id="t_min_s" type="time" min="00:00:30">
            <input id="t_min_ms" type="time" min="00:00:00.500">
            <input id="t_min_s_any" type="time" min="00:00:30" step="any">
            <input id="t_min_ms_any" type="time" min="00:00:00.500" step="any">
            <input id="t_min_s_120" type="time" min="00:00:30" step="120">
            <input id="t_min_ms_60" type="time" min="00:00:00.500" step="60">
            <input id="t_min_s_000" type="time" min="00:00:30.000">
            <input id="t_min_zero" type="time" min="00:00:00">
            <input id="t_min_zero_ms" type="time" min="00:00:00.000">
            <input id="t_max_s" type="time" max="00:00:30">
            <input id="t_max_ms" type="time" max="00:00:00.500">
            <input id="dt_min_s" type="datetime-local" min="2020-01-01T00:00:30">
            <input id="dt_min_ms" type="datetime-local" min="2020-01-01T00:00:00.500">
            <input id="dt_min_pre1970" type="datetime-local" min="1969-12-31T23:59:30.500">
            <input id="dt_min_zero" type="datetime-local" min="2020-01-01T00:00:00">
            <input id="dt_max_s" type="datetime-local" max="2020-01-01T00:00:30">
            <input id="t_def_cleared" type="time" value="12:34:30">
            "#,
        );
        let cases = [
            ("t_min_s", 3, Some(("hh:mm:ss", 0..2))),
            ("t_min_ms", 4, Some(("hh:mm:ss.sss", 0..2))),
            ("t_min_s_any", 3, Some(("hh:mm:ss", 0..2))),
            ("t_min_ms_any", 4, Some(("hh:mm:ss.sss", 0..2))),
            ("t_min_s_120", 3, Some(("hh:mm:ss", 0..2))),
            ("t_min_ms_60", 4, Some(("hh:mm:ss.sss", 0..2))),
            ("t_min_s_000", 3, Some(("hh:mm:ss", 0..2))),
            ("t_min_zero", 2, Some(("hh:mm", 0..2))),
            ("t_min_zero_ms", 2, Some(("hh:mm", 0..2))),
            ("t_max_s", 2, Some(("hh:mm", 0..2))),
            ("t_max_ms", 2, Some(("hh:mm", 0..2))),
            ("dt_min_s", 6, Some(("yyyy-mm-ddThh:mm:ss", 8..10))),
            ("dt_min_ms", 7, Some(("yyyy-mm-ddThh:mm:ss.sss", 8..10))),
            ("dt_min_pre1970", 7, Some(("yyyy-mm-ddThh:mm:ss.sss", 8..10))),
            ("dt_min_zero", 5, Some(("yyyy-mm-ddThh:mm", 8..10))),
            ("dt_max_s", 5, Some(("yyyy-mm-ddThh:mm", 8..10))),
        ];
        for (id, expected_count, expected_display) in cases {
            let el = doc.as_element(doc.get_element_by_id(id).unwrap()).unwrap();
            assert_eq!(el.temporal_segment_count(), expected_count, "{id}");
            assert_eq!(
                el.temporal_display(true),
                expected_display.map(|(text, range)| (text.to_owned(), Some(range))),
                "{id}"
            );
        }
        let mut cleared = doc
            .as_element(doc.get_element_by_id("t_def_cleared").unwrap())
            .unwrap()
            .clone();
        cleared.assign_value(String::new());
        assert_eq!(cleared.temporal_segment_count(), 2);
        assert_eq!(
            cleared.temporal_display(true),
            Some(("hh:mm".to_owned(), Some(0..2)))
        );
    }
}
