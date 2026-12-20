//! CSS filter functions, evaluated in the declared order in sRGB.
//! A missing filter is different from an identity filter: the latter
//! establishes a stacking context and a containing block.
use crate::values::{
    CssColor, UnitContext, parse_color, parse_number, parse_px, split_top_level_spaces,
};
use std::sync::Arc;
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Effect {
    Blur(f32),
    Brightness(f32),
    Contrast(f32),
    Grayscale(f32),
    HueRotate(f32),
    Invert(f32),
    Opacity(f32),
    Saturate(f32),
    Sepia(f32),
    Shadow {
        x: f32,
        y: f32,
        sigma: f32,
        color: CssColor,
    },
}
pub type Filters = Arc<[Effect]>;
const GREY: [f32; 3] = [0.2126, 0.7152, 0.0722];
const LUMA: [f32; 3] = [0.213, 0.715, 0.072];
fn adjust_matrix(mul: f32, bias: f32) -> [[f32; 4]; 3] {
    [
        [mul, 0., 0., bias],
        [0., mul, 0., bias],
        [0., 0., mul, bias],
    ]
}
fn saturate_matrix(fraction: f32, lum: [f32; 3]) -> [[f32; 4]; 3] {
    let [a, b, c] = lum.map(|x| (1. - fraction) * x);
    [
        [a + fraction, b, c, 0.],
        [a, b + fraction, c, 0.],
        [a, b, c + fraction, 0.],
    ]
}
fn hue_matrix(deg: f32) -> [[f32; 4]; 3] {
    let (s, c) = deg.to_radians().sin_cos();
    let [r, g, b] = LUMA;
    [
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
    ]
}
impl Effect {
    pub fn color_matrix(self) -> Option<[[f32; 4]; 3]> {
        Some(match self {
            Self::Brightness(n) => adjust_matrix(n, 0.),
            Self::Contrast(n) => adjust_matrix(n, 0.5 * (1. - n)),
            Self::Grayscale(v) => saturate_matrix(1. - v, GREY),
            Self::HueRotate(deg) => hue_matrix(deg),
            Self::Invert(v) => adjust_matrix(1. - 2. * v, v),
            Self::Saturate(n) => saturate_matrix(n, LUMA),
            Self::Sepia(v) => [
                [1. - 0.607 * v, 0.769 * v, 0.189 * v, 0.],
                [0.349 * v, 1. - 0.314 * v, 0.168 * v, 0.],
                [0.272 * v, 0.534 * v, 1. - 0.869 * v, 0.],
            ],
            Self::Blur(_) | Self::Opacity(_) | Self::Shadow { .. } => return None,
        })
    }
    pub fn identity(self) -> Self {
        match self {
            Self::Blur(_) => Self::Blur(0.),
            Self::Brightness(_) => Self::Brightness(1.),
            Self::Contrast(_) => Self::Contrast(1.),
            Self::Grayscale(_) => Self::Grayscale(0.),
            Self::HueRotate(_) => Self::HueRotate(0.),
            Self::Invert(_) => Self::Invert(0.),
            Self::Opacity(_) => Self::Opacity(1.),
            Self::Saturate(_) => Self::Saturate(1.),
            Self::Sepia(_) => Self::Sepia(0.),
            Self::Shadow { .. } => Self::Shadow {
                x: 0.,
                y: 0.,
                sigma: 0.,
                color: CssColor::TRANSPARENT,
            },
        }
    }
    pub fn interpolate(self, other: Self, p: f32) -> Option<Self> {
        let mix = |a: f32, b: f32| a + (b - a) * p;
        Some(match (self, other) {
            (Self::Blur(a), Self::Blur(b)) => Self::Blur(mix(a, b).max(0.)),
            (Self::Brightness(a), Self::Brightness(b)) => Self::Brightness(mix(a, b).max(0.)),
            (Self::Contrast(a), Self::Contrast(b)) => Self::Contrast(mix(a, b).max(0.)),
            (Self::Grayscale(a), Self::Grayscale(b)) => Self::Grayscale(mix(a, b).clamp(0., 1.)),
            (Self::HueRotate(a), Self::HueRotate(b)) => Self::HueRotate(mix(a, b)),
            (Self::Invert(a), Self::Invert(b)) => Self::Invert(mix(a, b).clamp(0., 1.)),
            (Self::Opacity(a), Self::Opacity(b)) => Self::Opacity(mix(a, b).clamp(0., 1.)),
            (Self::Saturate(a), Self::Saturate(b)) => Self::Saturate(mix(a, b).max(0.)),
            (Self::Sepia(a), Self::Sepia(b)) => Self::Sepia(mix(a, b).clamp(0., 1.)),
            (
                Self::Shadow {
                    x: ax,
                    y: ay,
                    sigma: asig,
                    color: ac,
                },
                Self::Shadow {
                    x: bx,
                    y: by,
                    sigma: bsig,
                    color: bc,
                },
            ) => Self::Shadow {
                x: mix(ax, bx),
                y: mix(ay, by),
                sigma: mix(asig, bsig).max(0.),
                color: crate::motion::mix_color(ac, bc, p),
            },
            _ => return None,
        })
    }
    pub fn css_text(self) -> String {
        let fmt = |v: f32| {
            let r = (v * 1000.).round() / 1000.;
            if r == 0. { "0".into() } else { format!("{r}") }
        };
        match self {
            Self::Blur(px) => format!("blur({}px)", fmt(px)),
            Self::Brightness(n) => format!("brightness({})", fmt(n)),
            Self::Contrast(n) => format!("contrast({})", fmt(n)),
            Self::Grayscale(n) => format!("grayscale({})", fmt(n)),
            Self::HueRotate(deg) => format!("hue-rotate({}deg)", fmt(deg)),
            Self::Invert(n) => format!("invert({})", fmt(n)),
            Self::Opacity(n) => format!("opacity({})", fmt(n)),
            Self::Saturate(n) => format!("saturate({})", fmt(n)),
            Self::Sepia(n) => format!("sepia({})", fmt(n)),
            Self::Shadow { x, y, sigma, color } => {
                let col = if color.a == 255 {
                    format!("rgb({}, {}, {})", color.r, color.g, color.b)
                } else {
                    format!(
                        "rgba({}, {}, {}, {})",
                        color.r,
                        color.g,
                        color.b,
                        fmt(color.a as f32 / 255.)
                    )
                };
                format!("drop-shadow({col} {}px {}px {}px)", fmt(x), fmt(y), fmt(sigma))
            }
        }
    }
}
pub fn css_text(filters: Option<&Filters>) -> String {
    let Some(list) = filters.filter(|f| !f.is_empty()) else {
        return "none".into();
    };
    list.iter()
        .map(|e| e.css_text())
        .collect::<Vec<_>>()
        .join(" ")
}
pub fn interpolate(a: Option<&Filters>, b: Option<&Filters>, p: f32) -> Option<Filters> {
    if p <= 0. {
        return a.cloned();
    }
    if p >= 1. {
        return b.cloned();
    }
    let sa = a.map_or(&[][..], |f| &f[..]);
    let sb = b.map_or(&[][..], |f| &f[..]);
    if sa.is_empty() && sb.is_empty() {
        return None;
    }
    let len = sa.len().max(sb.len());
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let item = match (sa.get(i).copied(), sb.get(i).copied()) {
            (Some(ea), Some(eb)) => ea.interpolate(eb, p),
            (Some(ea), None) => ea.interpolate(ea.identity(), p),
            (None, Some(eb)) => eb.identity().interpolate(eb, p),
            (None, None) => None,
        };
        let Some(mixed) = item else {
            return if p < 0.5 { a.cloned() } else { b.cloned() };
        };
        out.push(mixed);
    }
    Some(out.into())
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
        return Some(Effect::HueRotate(if arg.is_empty() {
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
        "grayscale" => Effect::Grayscale(v),
        "saturate" => Effect::Saturate(n),
        "invert" => Effect::Invert(v),
        "brightness" => Effect::Brightness(n),
        "contrast" => Effect::Contrast(n),
        "opacity" => Effect::Opacity(v),
        "sepia" => Effect::Sepia(v),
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
