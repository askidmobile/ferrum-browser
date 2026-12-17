//! Form control state shared by the DOM, layout and native input.
use crate::ElementData;
use std::ops::Range;

/// Sanitized numeric range parameters for `<input type="range">` per HTML §4.10.5.1.13.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RangeSpec {
    pub min: f64,
    pub max: f64,
    /// `None` represents `step="any"`.
    pub step: Option<f64>,
    pub step_decimals: u32,
}

fn parse_finite_f64(raw: Option<&str>) -> Option<f64> {
    raw?.trim().parse::<f64>().ok().filter(|v| v.is_finite())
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
    (frac - exp).clamp(0, 10) as u32
}

impl RangeSpec {
    pub fn default_value(&self) -> f64 {
        if self.max <= self.min {
            self.min
        } else {
            self.sanitize(self.min + (self.max - self.min) * 0.5)
        }
    }

    pub fn sanitize(&self, value: f64) -> f64 {
        if !value.is_finite() {
            return self.default_value();
        }
        if self.max <= self.min {
            return if self.min == 0.0 { 0.0 } else { self.min };
        }
        let clamped = value.clamp(self.min, self.max);
        let snapped = if let Some(step) = self.step {
            let max_steps = ((self.max - self.min) / step + 1e-12).floor().max(0.0);
            let n = ((clamped - self.min) / step).round().clamp(0.0, max_steps);
            let mut v = (self.min + n * step).clamp(self.min, self.max);
            if self.step_decimals <= 10 && v.abs() < 1e14 {
                let factor = 10f64.powi(self.step_decimals as i32);
                let rounded = (v * factor).round() / factor;
                if (rounded - v).abs() <= 1e-9 * step.max(1.0) {
                    v = rounded.clamp(self.min, self.max);
                }
            }
            v
        } else {
            clamped
        };
        if snapped == 0.0 { 0.0 } else { snapped }
    }

    pub fn format(&self, value: f64) -> String {
        let v = self.sanitize(value);
        if self.step.is_some() && self.step_decimals <= 10 && v.abs() < 1e14 {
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
        format!("{v}")
    }

    pub fn fraction(&self, value: f64) -> f32 {
        if self.max <= self.min {
            0.0
        } else {
            ((value - self.min) / (self.max - self.min)).clamp(0.0, 1.0) as f32
        }
    }

    pub fn value_from_fraction(&self, frac: f32) -> f64 {
        let f = (frac as f64).clamp(0.0, 1.0);
        self.sanitize(self.min + f * (self.max - self.min))
    }

    pub fn step_delta(&self) -> f64 {
        self.step.unwrap_or_else(|| {
            let span = self.max - self.min;
            if span > 0.0 { span / 100.0 } else { 1.0 }
        })
    }

    pub fn page_delta(&self) -> f64 {
        let step = self.step_delta();
        let tenth = (self.max - self.min) * 0.1;
        if let Some(s) = self.step {
            let steps = (tenth / s).round().max(1.0);
            steps * s
        } else {
            tenth.max(step)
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
        let min = parse_finite_f64(min_attr).unwrap_or(0.0);
        let raw_max = parse_finite_f64(max_attr).unwrap_or(100.0);
        let max = if raw_max < min { min } else { raw_max };
        let step = if step_attr.is_some_and(|s| s.trim().eq_ignore_ascii_case("any")) {
            None
        } else {
            Some(parse_finite_f64(step_attr).filter(|&s| s > 0.0).unwrap_or(1.0))
        };
        let step_decimals = decimal_places(min_attr).max(decimal_places(step_attr));
        RangeSpec {
            min,
            max,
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
        let (anchor, caret) = self.selection.unwrap_or((s.len(), s.len()));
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
            self.selection = None;
        }
    }
    pub fn replace_range(&mut self, range: Range<usize>, text: &str) {
        self.user_edited = false;
        let pos = range.start + text.len();
        self.input_value.replace_range(range, text);
        self.selection = Some((pos, pos));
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
}
