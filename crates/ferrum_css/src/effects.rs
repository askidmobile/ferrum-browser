//! CSS filter functions, evaluated in the declared order in sRGB.
//! A missing filter is different from an identity filter: the latter
//! establishes a stacking context and a containing block.
use crate::values::{
    CssColor, UnitContext, parse_color, parse_number, parse_px, split_top_level_spaces,
};
use std::rc::Rc;
#[derive(Debug, Clone, Copy)]
pub enum Effect {
    Matrix([[f32; 4]; 3]),
    Opacity(f32),
    Blur(f32),
    Shadow {
        x: f32,
        y: f32,
        sigma: f32,
        color: CssColor,
    },
}
pub type Filters = Rc<[Effect]>;
const GREY: [f32; 3] = [0.2126, 0.7152, 0.0722];
const LUMA: [f32; 3] = [0.213, 0.715, 0.072];
fn adjust(mul: f32, bias: f32) -> Effect {
    Effect::Matrix([
        [mul, 0., 0., bias],
        [0., mul, 0., bias],
        [0., 0., mul, bias],
    ])
}
fn saturate(fraction: f32, lum: [f32; 3]) -> Effect {
    let [a, b, c] = lum.map(|x| (1. - fraction) * x);
    Effect::Matrix([
        [a + fraction, b, c, 0.],
        [a, b + fraction, c, 0.],
        [a, b, c + fraction, 0.],
    ])
}
fn hue(deg: f32) -> Effect {
    let (s, c) = deg.to_radians().sin_cos();
    let [r, g, b] = LUMA;
    Effect::Matrix([
        [
            r + (1. - r) * c - r * s,
            g - g * c - g * s,
            b - b * c + (1. - b) * s,
            0.,
        ],
        [
            r - r * c + 0.143 * s,
            g + (1. - g) * c + 0.140 * s,
            b - b * c - 0.283 * s,
            0.,
        ],
        [
            r - r * c - (1. - r) * s,
            g - g * c + g * s,
            b + (1. - b) * c + b * s,
            0.,
        ],
    ])
}
fn length(s: &str, ctx: UnitContext) -> Option<f32> {
    if s.contains('%') || s.parse::<f32>().is_ok_and(|v| v != 0.) {
        return None;
    }
    parse_px(s, ctx).filter(|n| n.is_finite())
}
fn shadow(raw: &str, current: CssColor, ctx: UnitContext) -> Option<Effect> {
    let mut color = None;
    let mut offsets = Vec::new();
    for token in split_top_level_spaces(raw) {
        if let Some(len) = length(token, ctx) {
            if offsets.len() >= 3 {
                return None;
            }
            offsets.push(len);
        } else if color.is_none() {
            color = Some(parse_color(token, current)?);
        } else {
            return None;
        }
    }
    let sigma = offsets.get(2).copied().unwrap_or(0.);
    if sigma < 0. {
        return None;
    }
    Some(Effect::Shadow {
        x: *offsets.first()?,
        y: *offsets.get(1)?,
        sigma,
        color: color.unwrap_or(current),
    })
}
fn effect(name: &str, arg: &str, current: CssColor, ctx: UnitContext) -> Option<Effect> {
    if name == "hue-rotate" {
        return Some(hue(if arg.is_empty() {
            0.
        } else {
            crate::gradient::angle(arg)?
        }));
    }
    if name == "drop-shadow" {
        return shadow(arg, current, ctx);
    }
    if name == "blur" {
        let px = if arg.is_empty() {
            0.
        } else {
            length(arg, ctx)?
        };
        return (px >= 0.).then_some(Effect::Blur(px));
    }
    let n = if arg.is_empty() {
        1.
    } else if let Some(v) = arg.strip_suffix('%') {
        v.parse::<f32>().ok()? / 100.
    } else {
        parse_number(arg, ctx)?
    };
    if !n.is_finite() || n < 0. {
        return None;
    }
    let v = n.min(1.);
    Some(match name {
        "grayscale" => saturate(1. - v, GREY),
        "saturate" => saturate(n, LUMA),
        "invert" => adjust(1. - 2. * v, v),
        "brightness" => adjust(n, 0.),
        "contrast" => adjust(n, 0.5 * (1. - n)),
        "opacity" => Effect::Opacity(v),
        "sepia" => Effect::Matrix([
            [1. - 0.607 * v, 0.769 * v, 0.189 * v, 0.],
            [0.349 * v, 1. - 0.314 * v, 0.168 * v, 0.],
            [0.272 * v, 0.534 * v, 1. - 0.869 * v, 0.],
        ]),
        _ => return None,
    })
}
pub(crate) fn parse(raw: &str, current: CssColor, ctx: UnitContext) -> Option<Filters> {
    let normalized = raw.trim().to_ascii_lowercase();
    let mut text = normalized.as_str();
    let mut list = Vec::new();
    while !text.is_empty() {
        if list.len() >= 32 {
            return None;
        }
        let (name, rest) = text.split_once('(')?;
        let mut depth = 1;
        let end = rest.char_indices().find_map(|(i, c)| {
            if c == '(' {
                depth += 1
            }
            if c == ')' {
                depth -= 1
            }
            (depth == 0).then_some(i)
        })?;
        list.push(effect(name, rest[..end].trim(), current, ctx)?);
        text = rest[end + 1..].trim_start();
    }
    (!list.is_empty()).then(|| list.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn css_filter_list_parsing_uses_function_boundaries() {
        let parse = |s: &str| parse(s, CssColor::WHITE, UnitContext::default());
        let f=parse("saturate(50%)brightness(.8) drop-shadow(rgba(0, 20, 20, .5) -4px 2px 3px) blur(1.25em) hue-rotate(.25turn)").unwrap();
        assert_eq!(f.len(), 5);
        assert!(matches!(
            f[2],
            Effect::Shadow {
                x: -4.,
                y: 2.,
                sigma: 3.,
                color: CssColor { g: 20, a: 128, .. }
            }
        ));
        assert!(matches!(
            parse("opacity(125%)").unwrap()[0],
            Effect::Opacity(1.)
        ));
        for invalid in [
            "",
            "blur(1)",
            "contrast(-1)",
            "blur(-1px)",
            "opacity(1) unknown()",
            "saturate(NaN)",
            "blur(5%)",
            "drop-shadow(0 1px 1px 2px)",
            "brightness(1)broken",
        ] {
            assert!(parse(invalid).is_none(), "{invalid}");
        }
    }
}
