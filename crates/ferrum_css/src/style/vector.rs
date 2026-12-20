//! Inherited presentation properties shared by inline SVG and CSSOM.
//! Omitted values remain distinct from explicit initials. A <use> instance
//! inherits omitted properties from its instance parent during painting.
use super::{ComputedStyle, LengthVal, UnitContext, parse_length};
use std::sync::Arc;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VectorStyle {
    pub fill_url: Option<String>,
    pub stroke_url: Option<String>,
    pub fill_opacity: Option<f32>,
    pub stroke_opacity: Option<f32>,
    pub stroke_width: Option<LengthVal>,
    pub stroke_linecap: Option<&'static str>,
    pub stroke_dashoffset: Option<LengthVal>,
    pub stroke_dasharray: Option<Vec<LengthVal>>,
    pub fill_rule: Option<&'static str>,
    pub text_anchor: Option<&'static str>,
    pub dominant_baseline: Option<&'static str>,
}

impl ComputedStyle {
    pub fn vector_style(&self) -> &VectorStyle {
        const EMPTY: VectorStyle = VectorStyle {
            fill_url: None,
            stroke_url: None,
            fill_opacity: None,
            stroke_opacity: None,
            stroke_width: None,
            stroke_linecap: None,
            stroke_dashoffset: None,
            stroke_dasharray: None,
            fill_rule: None,
            text_anchor: None,
            dominant_baseline: None,
        };
        self.vector.as_deref().unwrap_or(&EMPTY)
    }

    fn vector_mut(&mut self) -> &mut VectorStyle {
        Arc::make_mut(self.vector.get_or_insert_with(Default::default))
    }

    pub fn set_fill_url(&mut self, value: Option<String>) {
        if value.is_some() || self.vector.is_some() {
            self.vector_mut().fill_url = value;
        }
    }

    pub fn set_stroke_url(&mut self, value: Option<String>) {
        if value.is_some() || self.vector.is_some() {
            self.vector_mut().stroke_url = value;
        }
    }

    pub fn set_stroke_dashoffset(&mut self, value: LengthVal) {
        self.vector_mut().stroke_dashoffset = Some(value);
    }

    pub fn set_stroke_width(&mut self, value: LengthVal) {
        self.vector_mut().stroke_width = Some(value);
    }

    pub fn set_fill_opacity(&mut self, value: f32) {
        self.vector_mut().fill_opacity = Some(value.clamp(0., 1.));
    }

    pub fn set_stroke_opacity(&mut self, value: f32) {
        self.vector_mut().stroke_opacity = Some(value.clamp(0., 1.));
    }
}

pub(crate) fn parse_svg_length(value: &str, ctx: UnitContext, allow_negative: bool) -> Option<LengthVal> {
    let len = parse_length(value, ctx).or_else(|| {
        value
            .trim()
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(LengthVal::Px)
    })?;
    match len {
        LengthVal::Auto | LengthVal::None => None,
        LengthVal::Px(n) | LengthVal::Percent(n) if !allow_negative && n < 0. => None,
        other => Some(other),
    }
}

pub(super) fn alpha(value: &str, ctx: UnitContext) -> Option<f32> {
    value
        .strip_suffix('%')
        .and_then(|n| n.parse::<f32>().ok())
        .map(|n| n / 100.)
        .or_else(|| crate::values::parse_number(value, ctx))
        .filter(|n| n.is_finite())
        .map(|n| n.clamp(0., 1.))
}

fn keyword(value: &str, options: &[&'static str]) -> Option<&'static str> {
    options
        .iter()
        .copied()
        .find(|k| value.eq_ignore_ascii_case(k))
}

pub(super) fn apply(st: &mut ComputedStyle, prop: &str, value: &str, ctx: UnitContext) {
    match prop {
        "fill-opacity" | "stroke-opacity" => {
            if let Some(n) = alpha(value, ctx) {
                if prop == "fill-opacity" {
                    st.vector_mut().fill_opacity = Some(n);
                } else {
                    st.vector_mut().stroke_opacity = Some(n);
                }
            }
        }
        "stroke-width" => {
            if let Some(width) = parse_svg_length(value, ctx, false) {
                st.vector_mut().stroke_width = Some(width);
            }
        }
        "stroke-linecap" => {
            if let Some(v) = keyword(value, &["butt", "round", "square"]) {
                st.vector_mut().stroke_linecap = Some(v);
            }
        }
        "stroke-dashoffset" => {
            if let Some(offset) = parse_svg_length(value, ctx, true) {
                st.vector_mut().stroke_dashoffset = Some(offset);
            }
        }
        "stroke-dasharray" => {
            let trimmed = value.trim();
            if trimmed.eq_ignore_ascii_case("none") {
                st.vector_mut().stroke_dasharray = Some(Vec::new());
            } else {
                let mut list = Vec::new();
                let mut ok = true;
                for part in trimmed
                    .split(|c: char| c == ',' || c.is_ascii_whitespace())
                    .filter(|s| !s.is_empty())
                {
                    if list.len() >= 128 {
                        break;
                    }
                    if let Some(len) = parse_svg_length(part, ctx, false) {
                        list.push(len);
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok && !list.is_empty() {
                    st.vector_mut().stroke_dasharray = Some(list);
                }
            }
        }
        "fill-rule" => {
            if let Some(v) = keyword(value, &["nonzero", "evenodd"]) {
                st.vector_mut().fill_rule = Some(v);
            }
        }
        "text-anchor" => {
            if let Some(v) = keyword(value, &["start", "middle", "end"]) {
                st.vector_mut().text_anchor = Some(v);
            }
        }
        "dominant-baseline" => {
            if let Some(v) = keyword(
                value,
                &[
                    "auto",
                    "alphabetic",
                    "middle",
                    "central",
                    "hanging",
                    "mathematical",
                    "ideographic",
                    "text-before-edge",
                    "text-after-edge",
                    "text-top",
                    "text-bottom",
                ],
            ) {
                st.vector_mut().dominant_baseline = Some(v);
            }
        }
        _ => {}
    }
}

pub(super) fn copy(st: &mut ComputedStyle, from: &ComputedStyle, prop: &str) {
    let src = from.vector_style();
    let dest = st.vector_mut();
    match prop {
        "fill-opacity" => dest.fill_opacity = src.fill_opacity.or(Some(1.)),
        "stroke-opacity" => dest.stroke_opacity = src.stroke_opacity.or(Some(1.)),
        "stroke-width" => dest.stroke_width = src.stroke_width.clone().or(Some(LengthVal::Px(1.))),
        "stroke-linecap" => dest.stroke_linecap = src.stroke_linecap.or(Some("butt")),
        "stroke-dashoffset" => {
            dest.stroke_dashoffset = src.stroke_dashoffset.clone().or(Some(LengthVal::Px(0.)))
        }
        "stroke-dasharray" => {
            dest.stroke_dasharray = src.stroke_dasharray.clone().or_else(|| Some(Vec::new()))
        }
        "fill-rule" => dest.fill_rule = src.fill_rule.or(Some("nonzero")),
        "text-anchor" => dest.text_anchor = src.text_anchor.or(Some("start")),
        "dominant-baseline" => dest.dominant_baseline = src.dominant_baseline.or(Some("auto")),
        _ => {}
    }
}
