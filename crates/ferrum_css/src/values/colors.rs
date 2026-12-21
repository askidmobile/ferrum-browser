//! Absolute OKLCH and sRGB/Lab mixing for the engine's 8-bit sRGB output.
use super::{CssColor, simple_color, split_top_level_char, split_top_level_spaces};
use crate::validate::is_valid_number as number;

pub(super) fn parse(s: &str, current: CssColor, dark: bool) -> Option<CssColor> {
    if !s.starts_with("oklch(") && !s.starts_with("color-mix(") && !s.starts_with("light-dark(") {
        return simple_color(s, current, dark);
    }
    let rgba = resolve(s, current, dark, 0)?;
    let [r, g, b, a] = rgba.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
    Some(CssColor::rgba(r, g, b, a))
}

// Keep nested functions in floating point until the final conversion to CssColor.
fn resolve(s: &str, current: CssColor, dark: bool, depth: u8) -> Option<[f64; 4]> {
    if depth > 24 {
        return None;
    }
    let body = |prefix: &str| s.strip_prefix(prefix)?.strip_suffix(')');
    if let Some(inner) = body("oklch(") {
        return oklch(inner);
    }
    if let Some(inner) = body("color-mix(") {
        return mix(inner, current, dark, depth + 1);
    }
    if let Some(inner) = body("light-dark(") {
        let args = split_top_level_char(inner, b',');
        let [a, b] = args.as_slice() else { return None };
        let light = resolve(a, current, dark, depth + 1)?;
        let shade = resolve(b, current, dark, depth + 1)?;
        return Some(if dark { shade } else { light });
    }
    Some(
        simple_color(s, current, dark)?
            .to_rgba_array()
            .map(|x| f64::from(x) / 255.0),
    )
}

fn percentage(s: &str) -> Option<f64> {
    let p = number(s.strip_suffix('%')?)?;
    (0.0..=100.0).contains(&p).then_some(p / 100.0)
}

// CSS Color 5 §3. Normalize omitted weights before premultiplication. A
// specified sum below 100% reduces output alpha, not the RGB components.
fn mix(inner: &str, current: CssColor, dark: bool, depth: u8) -> Option<[f64; 4]> {
    let parts = split_top_level_char(inner, b',');
    let (space, stops) = parts.split_first()?;
    let mut words = space.split_ascii_whitespace();
    if words.next()? != "in" || stops.len() < 2 {
        return None;
    }
    let lab = match words.next()? {
        "lab" => true,
        "srgb" => false,
        _ => return None,
    };
    if words.next().is_some() {
        return None;
    }
    let mut specified = 0.0;
    let mut missing = 0usize;
    let mut colors = Vec::with_capacity(stops.len());
    for stop in stops {
        let words = split_top_level_spaces(stop);
        let (color, weight) = match words.as_slice() {
            [c] => (*c, None),
            [p, c] if p.ends_with('%') => (*c, Some(percentage(p)?)),
            [c, p] => (*c, Some(percentage(p)?)),
            _ => return None,
        };
        let mut rgba = resolve(color, current, dark, depth)?;
        if lab {
            rgba = to_lab(rgba);
        }
        if let Some(w) = weight {
            specified += w;
        } else {
            missing += 1;
        }
        colors.push((rgba, weight));
    }
    if missing == 0 && specified == 0.0 {
        return None;
    }
    let share = (1.0 - specified).max(0.0) / missing.max(1) as f64;
    let mut result = [0.0; 4];
    for (rgba, weight) in colors {
        let alpha = rgba[3] * weight.unwrap_or(share);
        result[3] += alpha;
        for i in 0..3 {
            result[i] += rgba[i] * alpha;
        }
    }
    if result[3] > 0.0 {
        for i in 0..3 {
            result[i] /= result[3];
        }
        result[3] /= specified.max(1.0);
    }
    if lab && result[3] > 0.0 {
        result = from_lab(result);
    }
    result.iter().all(|v| v.is_finite()).then_some(result)
}

// CSS Color 4. The matrices include Bradford adaptation between the sRGB
// D65 white point and the D50 white point used for CIE Lab.
const D50: [f64; 3] = [0.3457 / 0.3585, 1., 0.2958 / 0.3585];
const DELTA: f64 = 6. / 29.;

fn to_lab([r, g, b, alpha]: [f64; 4]) -> [f64; 4] {
    let [r, g, b] = [r, g, b].map(|v| {
        if v.abs() <= 0.04045 {
            v / 12.92
        } else {
            ((v.abs() + 0.055) / 1.055).powf(2.4).copysign(v)
        }
    });
    let xyz = [
        0.4360657469 * r + 0.3851515096 * g + 0.1430784199 * b,
        0.2224931771 * r + 0.7168870131 * g + 0.0606198098 * b,
        0.0139239215 * r + 0.0970813242 * g + 0.7140993568 * b,
    ];
    let [x, y, z] = [0, 1, 2].map(|i| {
        let v = xyz[i] / D50[i];
        if v > DELTA * DELTA * DELTA {
            v.cbrt()
        } else {
            v / (3. * DELTA * DELTA) + 4. / 29.
        }
    });
    [116. * y - 16., 500. * (x - y), 200. * (y - z), alpha]
}

fn from_lab([lightness, a, b, alpha]: [f64; 4]) -> [f64; 4] {
    let y = (lightness + 16.) / 116.;
    let f = [y + a / 500., y, y - b / 200.];
    let [x, y, z] = [0, 1, 2].map(|i| {
        let v = f[i];
        D50[i]
            * if v > DELTA {
                v * v * v
            } else {
                3. * DELTA * DELTA * (v - 4. / 29.)
            }
    });
    [
        srgb(3.134135956 * x - 1.617386333 * y - 0.490661947 * z),
        srgb(-0.978795503 * x + 1.916254568 * y + 0.033442731 * z),
        srgb(0.071955379 * x - 0.228976826 * y + 1.405386058 * z),
        alpha,
    ]
}

fn component(s: &str, scale: f64) -> Option<f64> {
    if let Some(p) = s.strip_suffix('%') {
        Some(number(p)? / 100.0 * scale)
    } else {
        number(s)
    }
}

fn hue(s: &str) -> Option<f64> {
    let (n, period) = if let Some(n) = s.strip_suffix("turn") {
        (n, 1.0)
    } else if let Some(n) = s.strip_suffix("grad") {
        (n, 400.0)
    } else if let Some(n) = s.strip_suffix("rad") {
        (n, std::f64::consts::TAU)
    } else {
        (s.strip_suffix("deg").unwrap_or(s), 360.0)
    };
    Some(number(n)?.rem_euclid(period) / period * std::f64::consts::TAU)
}

fn srgb(v: f64) -> f64 {
    if v.abs() <= 0.0031308 {
        v * 12.92
    } else {
        (1.055 * v.abs().powf(1.0 / 2.4) - 0.055).copysign(v)
    }
}

fn oklch(inner: &str) -> Option<[f64; 4]> {
    let (channels, alpha) = if let Some((c, a)) = inner.split_once('/') {
        (c, component(a.trim(), 1.0)?.clamp(0.0, 1.0))
    } else {
        (inner, 1.0)
    };
    let mut tokens = channels.split_ascii_whitespace();
    let lightness = component(tokens.next()?, 1.0)?.clamp(0.0, 1.0);
    let chroma = component(tokens.next()?, 0.4)?.max(0.0);
    let (sin, cos) = hue(tokens.next()?)?.sin_cos();
    if tokens.next().is_some() {
        return None;
    }
    // CSS Color 4 §9.4. Endpoints of display lightness are achromatic,
    // even if a nonzero chroma would produce out-of-gamut RGB channels.
    if lightness == 0.0 || lightness == 1.0 {
        return Some([lightness, lightness, lightness, alpha]);
    }
    // CSS Color 4. Convert polar OKLCH to Oklab, then undo the cube roots
    // of LMS and transform to linear sRGB (D65).
    let a = chroma * cos;
    let b = chroma * sin;
    let l = (lightness + 0.3963377774 * a + 0.2158037573 * b).powi(3);
    let m = (lightness - 0.1055613458 * a - 0.0638541728 * b).powi(3);
    let s = (lightness - 0.0894841775 * a - 1.2914855480 * b).powi(3);
    let rgba = [
        srgb(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s),
        srgb(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s),
        srgb(-0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s),
        alpha,
    ];
    rgba.iter().all(|x| x.is_finite()).then_some(rgba)
}

#[cfg(test)]
mod tests {
    use crate::values::{CssColor, parse_color, parse_color_themed};

    #[test]
    fn absolute_oklch_scales_percentages_and_wraps_angles() {
        for raw in [
            "oklch(.5 .1 120)",
            "OKLCH(50% 25% -240deg)",
            "oklch(0.5 1e-1 0.333333333turn)",
            "oklch(.5 .1 2.0943951rad)",
            "oklch(.5 .1 133.33333grad / 200%)",
        ] {
            assert_eq!(
                parse_color(raw, CssColor::BLACK),
                Some(CssColor::rgb(92, 107, 33)),
                "{raw}"
            );
        }
        for (raw, expected) in [
            (
                "oklch(.62795536 .2576833 29.233885)",
                CssColor::rgb(255, 0, 0),
            ),
            ("oklch(.5 0 75/50%)", CssColor::rgba(99, 99, 99, 128)),
            ("oklch(0.5 -1 0 / .25)", CssColor::rgba(99, 99, 99, 64)),
            ("oklch(200% 0 0)", CssColor::WHITE),
            ("oklch(-1 0 0)", CssColor::BLACK),
            ("oklch(0 .2 120 / .5)", CssColor::rgba(0, 0, 0, 128)),
            ("oklch(1 .2 120 / 25%)", CssColor::rgba(255, 255, 255, 64)),
            ("oklch(-10% .2 30deg)", CssColor::BLACK),
            ("oklch(1.5 .2 200)", CssColor::WHITE),
        ] {
            assert_eq!(parse_color(raw, CssColor::BLACK), Some(expected), "{raw}");
        }
    }

    #[test]
    fn srgb_mixes_premultiplied_colors_and_preserves_context() {
        for (raw, expected) in [
            ("color-mix(in srgb,red,blue)", CssColor::rgb(128, 0, 128)),
            (
                "color-mix(in lab,black,white)",
                CssColor::rgb(119, 119, 119),
            ),
            ("color-mix(in lab, red, red)", CssColor::rgb(255, 0, 0)),
            (
                "color-mix(in lab, red 8%, transparent)",
                CssColor::rgba(255, 0, 0, 20),
            ),
            (
                "color-mix(In  SRGB, 25% red, blue)",
                CssColor::rgb(64, 0, 191),
            ),
            (
                "color-mix(in srgb,red 75%,blue 75%)",
                CssColor::rgb(128, 0, 128),
            ),
            (
                "color-mix(in srgb,red 25%,blue 25%)",
                CssColor::rgba(128, 0, 128, 128),
            ),
            (
                "color-mix(in srgb,currentColor 25%,transparent)",
                CssColor::rgba(0, 255, 0, 64),
            ),
            (
                "color-mix(in srgb,red,blue,lime)",
                CssColor::rgb(85, 85, 85),
            ),
            (
                "color-mix(in srgb, rgb(255,0,0), light-dark(white,blue))",
                CssColor::rgb(128, 0, 128),
            ),
            (
                "color-mix(in srgb, color-mix(in srgb, red, blue), oklch(0 0 0))",
                CssColor::rgb(64, 0, 64),
            ),
        ] {
            assert_eq!(
                parse_color_themed(raw, CssColor::rgb(0, 255, 0), true),
                Some(expected),
                "{raw}"
            );
        }
    }

    #[test]
    fn invalid_and_excessively_nested_colors_are_rejected() {
        for raw in [
            "oklch(50% .2)",
            "oklch(50%,.2,120)",
            "oklch(50% .2 120 1)",
            "oklch(50% .2 120px)",
            "oklch(1. 0 0)",
            "oklch(NaN 0 0)",
            "oklch(.5 .1 0 / 0.2 / 0.5)",
            "oklch(.5 1e300 50)",
            "oklch(1 .2 invalid / .5)",
            "color-mix(in srgb, blue)",
            "color-mix(in srgb, red 101%, white)",
            "color-mix(in srgb, red 0%, white 0%)",
            "color-mix(in srgb, red -1%, white)",
            "color-mix(in srgb, red 50%, white,)",
            "color-mix(in srgb, red 50%, bogus)",
            "color-mix(in srgb, red 100%, oklch(foo) 0%)",
            "light-dark(blue, invalid)",
            "color-mix(in xyz, red, blue)",
        ] {
            assert!(parse_color(raw, CssColor::BLACK).is_none(), "{raw}");
        }
        let deep = format!(
            "{}red{}",
            "color-mix(in srgb, blue,".repeat(80),
            ")".repeat(80)
        );
        assert!(parse_color(&deep, CssColor::BLACK).is_none());
    }
}
