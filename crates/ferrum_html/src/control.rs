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

impl ElementData {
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
}
