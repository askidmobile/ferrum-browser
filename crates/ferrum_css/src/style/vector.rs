//! Inherited presentation properties shared by inline SVG and CSSOM.
//! Omitted values remain distinct from explicit initials. A <use> instance
//! inherits omitted properties from its instance parent during painting.
use super::{ComputedStyle, LengthVal, UnitContext, parse_length};
use std::rc::Rc;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VectorStyle {
    pub fill_opacity: Option<f32>,
    pub stroke_opacity: Option<f32>,
    pub stroke_width: Option<LengthVal>,
    pub fill_rule: Option<&'static str>,
    pub text_anchor: Option<&'static str>,
    pub dominant_baseline: Option<&'static str>,
}

impl ComputedStyle {
    pub fn vector_style(&self) -> &VectorStyle {
        const EMPTY: VectorStyle = VectorStyle {
            fill_opacity: None,
            stroke_opacity: None,
            stroke_width: None,
            fill_rule: None,
            text_anchor: None,
            dominant_baseline: None,
        };
        self.vector.as_deref().unwrap_or(&EMPTY)
    }

    fn vector_mut(&mut self) -> &mut VectorStyle {
        Rc::make_mut(self.vector.get_or_insert_with(Default::default))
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
            // Unlike regular CSS lengths, unitless SVG user units are valid.
            let width = parse_length(value, ctx).or_else(|| {
                value
                    .parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .map(LengthVal::Px)
            });
            match width {
                None | Some(LengthVal::Auto | LengthVal::None) => {}
                Some(LengthVal::Px(n) | LengthVal::Percent(n)) if n < 0. => {}
                width => st.vector_mut().stroke_width = width,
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
        "fill-rule" => dest.fill_rule = src.fill_rule.or(Some("nonzero")),
        "text-anchor" => dest.text_anchor = src.text_anchor.or(Some("start")),
        "dominant-baseline" => dest.dominant_baseline = src.dominant_baseline.or(Some("auto")),
        _ => {}
    }
}
