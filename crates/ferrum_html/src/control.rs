//! Form control state shared by the DOM, layout and native input.
use crate::ElementData;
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
        let pos = range.start + text.len();
        self.input_value.replace_range(range, text);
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
}
