//! CSS3 value types & parsers: Colors (hex, rgb/rgba, hsl/hsla, 148 named),
//! Dimensions & `calc()`, Linear Gradients, and Box Shadows.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CssColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl CssColor {
    pub const TRANSPARENT: Self = Self::rgba(0, 0, 0, 0);
    pub const BLACK: Self = Self::rgb(0, 0, 0);
    pub const WHITE: Self = Self::rgb(255, 255, 255);

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub fn with_opacity(self, opacity: f32) -> Self {
        Self {
            r: self.r,
            g: self.g,
            b: self.b,
            a: ((self.a as f32) * opacity.clamp(0.0, 1.0)).round() as u8,
        }
    }

    pub fn to_rgba_array(self) -> [u8; 4] {
        [self.r, self.g, self.b, self.a]
    }

    pub fn to_bgra_u32(self) -> u32 {
        ((self.a as u32) << 24)
            | ((self.r as u32) << 16)
            | ((self.g as u32) << 8)
            | (self.b as u32)
    }
}

mod colors;

/// Lowercase ASCII only when the value actually contains uppercase letters.
/// CSS authored values are overwhelmingly lowercase already, so this avoids a
/// heap allocation on every color/length declaration during the cascade.
pub(crate) fn ascii_lower(s: &str) -> std::borrow::Cow<'_, str> {
    if s.bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Owned(s.to_ascii_lowercase())
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

pub fn parse_color_themed(
    raw: &str,
    current_color: CssColor,
    dark_mode: bool,
) -> Option<CssColor> {
    let s = raw.trim();
    if s.starts_with('#') {
        return simple_color(s, current_color, dark_mode);
    }
    let lower = ascii_lower(s);
    colors::parse(lower.as_ref(), current_color, dark_mode)
}

pub fn parse_color(raw: &str, current_color: CssColor) -> Option<CssColor> {
    parse_color_themed(raw, current_color, false)
}

fn simple_color(s: &str, current_color: CssColor, dark_mode: bool) -> Option<CssColor> {
    match s {
        "canvas" => {
            return Some(if dark_mode {
                CssColor::rgb(30, 30, 30)
            } else {
                CssColor::WHITE
            });
        }
        "canvastext" => {
            return Some(if dark_mode {
                CssColor::rgb(238, 238, 238)
            } else {
                CssColor::BLACK
            });
        }
        "linktext" => {
            return Some(if dark_mode {
                CssColor::rgb(138, 180, 248)
            } else {
                CssColor::rgb(0, 0, 238)
            });
        }
        "visitedtext" => {
            return Some(if dark_mode {
                CssColor::rgb(197, 138, 249)
            } else {
                CssColor::rgb(85, 26, 139)
            });
        }
        _ => {}
    }
    if s.is_empty() {
        return None;
    }
    if s.eq_ignore_ascii_case("transparent") {
        return Some(CssColor::TRANSPARENT);
    }
    if s.eq_ignore_ascii_case("currentcolor") {
        return Some(current_color);
    }
    if let Some(hex) = s.strip_prefix('#') {
        let b = hex.as_bytes();
        return match b.len() {
            3 => Some(CssColor::rgb(
                hex_nib(b[0])? * 17,
                hex_nib(b[1])? * 17,
                hex_nib(b[2])? * 17,
            )),
            4 => Some(CssColor::rgba(
                hex_nib(b[0])? * 17,
                hex_nib(b[1])? * 17,
                hex_nib(b[2])? * 17,
                hex_nib(b[3])? * 17,
            )),
            6 => Some(CssColor::rgb(
                (hex_nib(b[0])? << 4) | hex_nib(b[1])?,
                (hex_nib(b[2])? << 4) | hex_nib(b[3])?,
                (hex_nib(b[4])? << 4) | hex_nib(b[5])?,
            )),
            8 => Some(CssColor::rgba(
                (hex_nib(b[0])? << 4) | hex_nib(b[1])?,
                (hex_nib(b[2])? << 4) | hex_nib(b[3])?,
                (hex_nib(b[4])? << 4) | hex_nib(b[5])?,
                (hex_nib(b[6])? << 4) | hex_nib(b[7])?,
            )),
            _ => None,
        };
    }

    if let Some(inner) = s
        .strip_prefix("rgba(")
        .or_else(|| s.strip_prefix("rgb("))
        .and_then(|x| x.strip_suffix(')'))
    {
        return parse_rgb_fn(inner);
    }
    if let Some(inner) = s
        .strip_prefix("hsla(")
        .or_else(|| s.strip_prefix("hsl("))
        .and_then(|x| x.strip_suffix(')'))
    {
        return parse_hsl_fn(inner);
    }

    named_color(s)
}

fn hex_nib(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|d| d as u8)
}

fn split_color_args(inner: &str) -> Vec<&str> {
    if inner.contains(',') {
        inner.split(',').map(str::trim).filter(|x| !x.is_empty()).collect()
    } else if let Some((rgb_part, alpha_part)) = inner.split_once('/') {
        let mut v: Vec<&str> = rgb_part.split_whitespace().collect();
        v.push(alpha_part.trim());
        v
    } else {
        inner.split_whitespace().collect()
    }
}

fn parse_channel_u8(s: &str) -> Option<u8> {
    if let Some(pct) = s.strip_suffix('%') {
        let v = pct.trim().parse::<f32>().ok()?;
        Some((v * 2.55).round().clamp(0.0, 255.0) as u8)
    } else {
        let v = s.trim().parse::<f32>().ok()?;
        Some(v.round().clamp(0.0, 255.0) as u8)
    }
}

fn parse_alpha_u8(s: &str) -> Option<u8> {
    if let Some(pct) = s.strip_suffix('%') {
        let v = pct.trim().parse::<f32>().ok()?;
        Some((v * 2.55).round().clamp(0.0, 255.0) as u8)
    } else {
        let v = s.trim().parse::<f32>().ok()?;
        Some((v.clamp(0.0, 1.0) * 255.0).round() as u8)
    }
}

fn parse_rgb_fn(inner: &str) -> Option<CssColor> {
    let args = split_color_args(inner);
    if args.len() < 3 {
        return None;
    }
    let r = parse_channel_u8(args[0])?;
    let g = parse_channel_u8(args[1])?;
    let b = parse_channel_u8(args[2])?;
    let a = if args.len() >= 4 {
        parse_alpha_u8(args[3])?
    } else {
        255
    };
    Some(CssColor::rgba(r, g, b, a))
}

fn parse_hsl_fn(inner: &str) -> Option<CssColor> {
    let args = split_color_args(inner);
    if args.len() < 3 {
        return None;
    }
    let h_str = args[0]
        .trim_end_matches("deg")
        .trim_end_matches("turn");
    let mut h = h_str.parse::<f32>().ok()?;
    if args[0].ends_with("turn") {
        h *= 360.0;
    }
    h = h.rem_euclid(360.0) / 360.0;
    // CSS Color 3: saturation and lightness in hsl()/hsla() MUST be percentages (`%`).
    let s_raw = args[1].strip_suffix('%')?;
    let l_raw = args[2].strip_suffix('%')?;
    let s = s_raw.parse::<f32>().ok()?.clamp(0.0, 100.0) / 100.0;
    let l = l_raw.parse::<f32>().ok()?.clamp(0.0, 100.0) / 100.0;
    let a = if args.len() >= 4 {
        parse_alpha_u8(args[3])?
    } else {
        255
    };

    let (r, g, b) = if s == 0.0 {
        let v = (l * 255.0).round() as u8;
        (v, v, v)
    } else {
        let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
        let p = 2.0 * l - q;
        let hue2rgb = |mut t: f32| -> u8 {
            if t < 0.0 {
                t += 1.0;
            }
            if t > 1.0 {
                t -= 1.0;
            }
            let c = if t < 1.0 / 6.0 {
                p + (q - p) * 6.0 * t
            } else if t < 0.5 {
                q
            } else if t < 2.0 / 3.0 {
                p + (q - p) * (2.0 / 3.0 - t) * 6.0
            } else {
                p
            };
            (c * 255.0).round().clamp(0.0, 255.0) as u8
        };
        (hue2rgb(h + 1.0 / 3.0), hue2rgb(h), hue2rgb(h - 1.0 / 3.0))
    };
    Some(CssColor::rgba(r, g, b, a))
}

fn named_color(name: &str) -> Option<CssColor> {
    // CSS Color 4 §6.1. System and contextual colors are handled separately.
    let (r, g, b) = match name {
        "black" => (0, 0, 0),
        "white" => (255, 255, 255),
        "red" => (255, 0, 0),
        "lime" => (0, 255, 0),
        "green" => (0, 128, 0),
        "blue" => (0, 0, 255),
        "yellow" => (255, 255, 0),
        "cyan" | "aqua" => (0, 255, 255),
        "magenta" | "fuchsia" => (255, 0, 255),
        "silver" => (192, 192, 192),
        "gray" | "grey" => (128, 128, 128),
        "darkgray" | "darkgrey" => (169, 169, 169),
        "dimgray" | "dimgrey" => (105, 105, 105),
        "lightgray" | "lightgrey" => (211, 211, 211),
        "gainsboro" => (220, 220, 220),
        "whitesmoke" => (245, 245, 245),
        "maroon" => (128, 0, 0),
        "olive" => (128, 128, 0),
        "purple" => (128, 0, 128),
        "rebeccapurple" => (102, 51, 153),
        "teal" => (0, 128, 128),
        "navy" => (0, 0, 128),
        "orange" => (255, 165, 0),
        "darkorange" => (255, 140, 0),
        "orangered" => (255, 69, 0),
        "coral" => (255, 127, 80),
        "tomato" => (255, 99, 71),
        "crimson" => (220, 20, 60),
        "firebrick" => (178, 34, 34),
        "darkred" => (139, 0, 0),
        "pink" => (255, 192, 203),
        "hotpink" => (255, 105, 180),
        "deeppink" => (255, 20, 147),
        "gold" => (255, 215, 0),
        "khaki" => (240, 230, 140),
        "beige" => (245, 245, 220),
        "ivory" => (255, 255, 240),
        "snow" => (255, 250, 250),
        "aliceblue" => (240, 248, 255),
        "azure" => (240, 255, 255),
        "lavender" => (230, 230, 250),
        "skyblue" => (135, 206, 235),
        "lightskyblue" => (135, 206, 250),
        "deepskyblue" => (0, 191, 255),
        "dodgerblue" => (30, 144, 255),
        "cornflowerblue" => (100, 149, 237),
        "steelblue" => (70, 130, 180),
        "royalblue" => (65, 105, 225),
        "midnightblue" => (25, 25, 112),
        "darkblue" => (0, 0, 139),
        "indigo" => (75, 0, 130),
        "violet" => (238, 130, 238),
        "plum" => (221, 160, 221),
        "orchid" => (218, 112, 214),
        "blueviolet" => (138, 43, 226),
        "forestgreen" => (34, 139, 34),
        "seagreen" => (46, 139, 87),
        "mediumseagreen" => (60, 179, 113),
        "lightgreen" => (144, 238, 144),
        "springgreen" => (0, 255, 127),
        "turquoise" => (64, 224, 208),
        "aquamarine" => (127, 255, 212),
        "slategray" | "slategrey" => (112, 128, 144),
        "darkslategray" | "darkslategrey" => (47, 79, 79),
        "lightslategray" | "lightslategrey" => (119, 136, 153),
        "brown" => (165, 42, 42),
        "saddlebrown" => (139, 69, 19),
        "sienna" => (160, 82, 45),
        "chocolate" => (210, 105, 30),
        "peru" => (205, 133, 63),
        "tan" => (210, 180, 140),
        "wheat" => (245, 222, 179),
        "antiquewhite" => (250, 235, 215),
        "bisque" => (255, 228, 196),
        "blanchedalmond" => (255, 235, 205),
        "burlywood" => (222, 184, 135),
        "cadetblue" => (95, 158, 160),
        "chartreuse" => (127, 255, 0),
        "cornsilk" => (255, 248, 220),
        "darkcyan" => (0, 139, 139),
        "darkgoldenrod" => (184, 134, 11),
        "darkgreen" => (0, 100, 0),
        "darkkhaki" => (189, 183, 107),
        "darkmagenta" => (139, 0, 139),
        "darkolivegreen" => (85, 107, 47),
        "darkorchid" => (153, 50, 204),
        "darksalmon" => (233, 150, 122),
        "darkseagreen" => (143, 188, 143),
        "darkslateblue" => (72, 61, 139),
        "darkturquoise" => (0, 206, 209),
        "darkviolet" => (148, 0, 211),
        "floralwhite" => (255, 250, 240),
        "ghostwhite" => (248, 248, 255),
        "goldenrod" => (218, 165, 32),
        "greenyellow" => (173, 255, 47),
        "honeydew" => (240, 255, 240),
        "indianred" => (205, 92, 92),
        "lavenderblush" => (255, 240, 245),
        "lawngreen" => (124, 252, 0),
        "lemonchiffon" => (255, 250, 205),
        "lightblue" => (173, 216, 230),
        "lightcoral" => (240, 128, 128),
        "lightcyan" => (224, 255, 255),
        "lightgoldenrodyellow" => (250, 250, 210),
        "lightpink" => (255, 182, 193),
        "lightsalmon" => (255, 160, 122),
        "lightseagreen" => (32, 178, 170),
        "lightsteelblue" => (176, 196, 222),
        "lightyellow" => (255, 255, 224),
        "limegreen" => (50, 205, 50),
        "linen" => (250, 240, 230),
        "mediumaquamarine" => (102, 205, 170),
        "mediumblue" => (0, 0, 205),
        "mediumorchid" => (186, 85, 211),
        "mediumpurple" => (147, 112, 219),
        "mediumslateblue" => (123, 104, 238),
        "mediumspringgreen" => (0, 250, 154),
        "mediumturquoise" => (72, 209, 204),
        "mediumvioletred" => (199, 21, 133),
        "mintcream" => (245, 255, 250),
        "mistyrose" => (255, 228, 225),
        "moccasin" => (255, 228, 181),
        "navajowhite" => (255, 222, 173),
        "oldlace" => (253, 245, 230),
        "olivedrab" => (107, 142, 35),
        "palegoldenrod" => (238, 232, 170),
        "palegreen" => (152, 251, 152),
        "paleturquoise" => (175, 238, 238),
        "palevioletred" => (219, 112, 147),
        "papayawhip" => (255, 239, 213),
        "peachpuff" => (255, 218, 185),
        "powderblue" => (176, 224, 230),
        "rosybrown" => (188, 143, 143),
        "salmon" => (250, 128, 114),
        "sandybrown" => (244, 164, 96),
        "seashell" => (255, 245, 238),
        "slateblue" => (106, 90, 205),
        "thistle" => (216, 191, 216),
        "yellowgreen" => (154, 205, 50),
        _ => return None,
    };
    Some(CssColor::rgb(r, g, b))
}

pub(crate) mod math;
pub use math::{Expression, number as parse_number};

#[derive(Debug, Clone, PartialEq)]
pub enum LengthVal {
    Auto,
    None,
    Px(f32),
    /// Direct font-relative sizing. Use the fallback until layout has a
    /// font system and can measure the actual advance of the zero glyph.
    Ch {
        count: f32,
        fallback: f32,
    },
    Percent(f32),
    Calc { px: f32, percent: f32 },
    Math(std::sync::Arc<Expression>),
}

impl LengthVal {
    pub fn zero() -> Self {
        Self::Px(0.0)
    }

    pub fn is_auto(&self) -> bool {
        matches!(self, Self::Auto)
    }

    pub fn resolve(&self, containing: f32) -> Option<f32> {
        match self {
            Self::Auto | Self::None => None,
            Self::Px(px) => Some(*px),
            Self::Ch { fallback, .. } => Some(*fallback),
            Self::Math(m) => m.resolve(containing),
            Self::Percent(p) => Some(containing * (p / 100.0)),
            Self::Calc { px, percent } => Some(px + containing * (percent / 100.0)),
        }
    }

    pub fn resolve_or(&self, containing: f32, default: f32) -> f32 {
        self.resolve(containing).unwrap_or(default)
    }

    pub fn clamp_non_negative(self) -> Self {
        match self {
            Self::Px(p) => Self::Px(if p <= 0.0 { 0.0 } else { p }),
            Self::Percent(p) => Self::Percent(if p <= 0.0 { 0.0 } else { p }),
            other => other,
        }
    }

    pub fn css_text(&self) -> String {
        let num = |n: f32| {
            let r = (n * 1000.0).round() / 1000.0;
            let v = if r == 0.0 { 0.0 } else { r };
            format!("{v}")
        };
        match self {
            Self::Auto => "auto".to_string(),
            Self::None => "none".to_string(),
            Self::Px(p) => format!("{}px", num(*p)),
            Self::Ch { count, .. } => format!("{}ch", num(*count)),
            Self::Percent(p) => format!("{}%", num(*p)),
            Self::Calc { px, percent } => {
                if *px >= 0.0 {
                    format!("calc({}% + {}px)", num(*percent), num(*px))
                } else {
                    format!("calc({}% - {}px)", num(*percent), num(-*px))
                }
            }
            Self::Math(m) => m.css_text(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct UnitContext {
    pub font_size: f32,
    pub root_font_size: f32,
    pub viewport_w: f32,
    pub viewport_h: f32,
    /// Nearest queryable content size, independently for the two axes.
    pub container: Option<(f32, f32)>,
}

impl Default for UnitContext {
    fn default() -> Self {
        Self {
            font_size: 16.0,
            root_font_size: 16.0,
            viewport_w: 1280.0,
            viewport_h: 800.0,
            container: None,
        }
    }
}

pub fn parse_length(raw: &str, ctx: UnitContext) -> Option<LengthVal> {
    // Reject non-finite dimensions instead of propagating NaNs into the
    // layout, clip and hit-test calculations.
    let value = parse_length_inner(raw, ctx)?;
    match value {
        LengthVal::Px(n) | LengthVal::Percent(n) if !n.is_finite() => None,
        LengthVal::Calc { px, percent } if !(px.is_finite() && percent.is_finite()) => None,
        _ => Some(value),
    }
}

fn parse_length_inner(raw: &str, ctx: UnitContext) -> Option<LengthVal> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("auto") {
        return Some(LengthVal::Auto);
    }
    if s.eq_ignore_ascii_case("none") {
        return Some(LengthVal::None);
    }
    if s.ends_with(')') && !s.starts_with('('){
        let lower = ascii_lower(s);
        return math::length(lower.as_ref(),ctx);
    }
    parse_single_dim(s, ctx)
}

pub fn parse_px(raw: &str, ctx: UnitContext) -> Option<f32> {
    parse_length(raw, ctx)?.resolve(ctx.font_size)
}

fn parse_single_dim(s: &str, ctx: UnitContext) -> Option<LengthVal> {
    let s = s.trim();
    if crate::validate::is_unitless_zero(s) {
        return Some(LengthVal::Px(0.0));
    }
    if let Some(v) = s.strip_suffix('%') {
        return v.trim().parse::<f32>().ok().filter(|n| n.is_finite()).map(LengthVal::Percent);
    }
    let mut lower_buf = String::new();
    let lower: &str = if s.bytes().any(|b| b.is_ascii_uppercase()) {
        lower_buf.push_str(s);
        lower_buf.make_ascii_lowercase();
        &lower_buf
    } else {
        s
    };
    if lower.contains("cq") {
        let (w,h) = ctx.container.unwrap_or((ctx.viewport_w,ctx.viewport_h));
        for (unit,base) in [("cqw",w),("cqi",w),("cqh",h),("cqb",h),("cqmin",w.min(h)),("cqmax",w.max(h))] {
            if let Some(num) = lower.strip_suffix(unit) {
                let px = num.trim().parse::<f32>().ok()? * (base / 100.);
                return px.is_finite().then_some(LengthVal::Px(px));
            }
        }
    }
    // `px` is the dominant unit; keep it first and keep `rem` before `em`
    // because `rem` ends with `em`.
    for (unit, factor) in [
        ("px", 1.0),
        ("rem", ctx.root_font_size),
        ("em", ctx.font_size),
        ("dvw", ctx.viewport_w / 100.0),
        ("svw", ctx.viewport_w / 100.0),
        ("lvw", ctx.viewport_w / 100.0),
        ("dvh", ctx.viewport_h / 100.0),
        ("svh", ctx.viewport_h / 100.0),
        ("lvh", ctx.viewport_h / 100.0),
        ("vw", ctx.viewport_w / 100.0),
        ("vh", ctx.viewport_h / 100.0),
        ("vmin", ctx.viewport_w.min(ctx.viewport_h) / 100.0),
        ("vmax", ctx.viewport_w.max(ctx.viewport_h) / 100.0),
        ("pt", 96.0 / 72.0),
        ("pc", 16.0),
        ("in", 96.0),
        ("cm", 96.0 / 2.54),
        ("mm", 96.0 / 25.4),
        ("ex", ctx.font_size * 0.5),
        ("ch", ctx.font_size * 0.52),
    ] {
        if let Some(num) = lower.strip_suffix(unit) {
            let px = num.trim().parse::<f32>().ok()? * factor;
            return px.is_finite().then_some(LengthVal::Px(px));
        }
    }
    // CSS2.1 §4.3.2: non-zero lengths require a unit (only `0` is valid unitless)
    None
}

#[derive(Debug, Clone)]
pub struct LinearGradient {
    /// CSS gradient angle in degrees (`0` = to top, `90` = to right, `180` = to bottom)
    pub angle_deg: f32,
    pub stops: Vec<(f32, CssColor)>,
}

pub fn parse_linear_gradient(raw: &str, current_color: CssColor) -> Option<LinearGradient> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let start_idx = lower.find("linear-gradient(")?;
    let rest = &trimmed[start_idx + 16..];
    let mut depth = 1i32;
    let mut end_idx = None;
    for (i, b) in rest.bytes().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    end_idx = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let inner = &rest[..end_idx?];
    let args = split_top_level_commas(inner);
    if args.len() < 2 {
        return None;
    }

    let mut angle_deg = 180.0f32;
    let mut stop_start = 0usize;
    let first_low = args[0].to_ascii_lowercase();
    if let Some(deg_str) = first_low.strip_suffix("deg") {
        if let Ok(d) = deg_str.trim().parse::<f32>() {
            angle_deg = d;
            stop_start = 1;
        }
    } else if let Some(turn_str) = first_low.strip_suffix("turn") {
        if let Ok(t) = turn_str.trim().parse::<f32>() {
            angle_deg = t * 360.0;
            stop_start = 1;
        }
    } else if first_low.starts_with("to ") {
        stop_start = 1;
        angle_deg = match first_low.trim() {
            "to top" => 0.0,
            "to top right" | "to right top" => 45.0,
            "to right" => 90.0,
            "to bottom right" | "to right bottom" => 135.0,
            "to bottom" => 180.0,
            "to bottom left" | "to left bottom" => 225.0,
            "to left" => 270.0,
            "to top left" | "to left top" => 315.0,
            _ => 180.0,
        };
    }

    let mut raw_stops: Vec<(Option<f32>, CssColor)> = Vec::new();
    for arg in &args[stop_start..] {
        let a = arg.trim();
        // Check trailing percentage stop position e.g. `#3b82f6 50%` or `rgba(0,0,0,0.5) 100%`
        if let Some(space) = a.rfind(char::is_whitespace) {
            let col_part = a[..space].trim();
            let pos_part = a[space..].trim();
            if let Some(pct) = pos_part.strip_suffix('%').and_then(|p| p.parse::<f32>().ok()) {
                if let Some(col) = parse_color(col_part, current_color) {
                    raw_stops.push((Some((pct / 100.0).clamp(0.0, 1.0)), col));
                    continue;
                }
            }
        }
        if let Some(col) = parse_color(a, current_color) {
            raw_stops.push((None, col));
        }
    }

    if raw_stops.len() < 2 {
        return None;
    }

    let n = raw_stops.len();
    let mut stops = Vec::with_capacity(n);
    for (i, (opt_pos, col)) in raw_stops.into_iter().enumerate() {
        let pos = opt_pos.unwrap_or(i as f32 / (n - 1) as f32);
        stops.push((pos, col));
    }
    Some(LinearGradient { angle_deg, stops })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxShadow {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: CssColor,
    /// Explicit and omitted currentColor both follow the element that
    /// ultimately paints the shadow, including after explicit inheritance.
    pub current_color: bool,
    pub inset: bool,
}

pub fn parse_box_shadows(
    raw: &str,
    ctx: UnitContext,
    current_color: CssColor,
) -> Vec<BoxShadow> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("none") || trimmed.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for item in split_top_level_commas(trimmed) {
        if let Some(sh) = parse_single_shadow(item, ctx, current_color) {
            out.push(sh);
        }
    }
    out
}

pub(crate) fn parse_single_shadow(
    s: &str,
    ctx: UnitContext,
    current_color: CssColor,
) -> Option<BoxShadow> {
    let tokens = split_top_level_spaces(s);
    let mut inset = false;
    let mut color: Option<CssColor> = None;
    let mut uses_current_color = true;
    let mut nums = Vec::new();

    for tok in tokens {
        if tok.eq_ignore_ascii_case("inset") {
            inset = true;
        } else if let Some(px) = parse_px(tok, ctx) {
            nums.push(px);
        } else if let Some(c) = parse_color(tok, current_color) {
            color = Some(c);
            uses_current_color = tok.eq_ignore_ascii_case("currentcolor");
        }
    }

    if nums.len() < 2 {
        return None;
    }
    Some(BoxShadow {
        offset_x: nums[0],
        offset_y: nums[1],
        blur: nums.get(2).copied().unwrap_or(0.0).max(0.0),
        spread: nums.get(3).copied().unwrap_or(0.0),
        color: color.unwrap_or(current_color),
        current_color: uses_current_color,
        inset,
    })
}

fn trim_keep_escaped_ws(s: &str) -> &str {
    let s = s.trim_start();
    let bytes = s.as_bytes();
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        let mut bs = 0usize;
        let mut j = end - 1;
        while j > 0 && bytes[j - 1] == b'\\' {
            bs += 1;
            j -= 1;
        }
        if bs % 2 == 1 {
            break;
        }
        end -= 1;
    }
    &s[..end]
}

pub fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut start = 0usize;
    for (i, b) in s.bytes().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth -= 1,
                b',' if depth == 0 => {
                    out.push(trim_keep_escaped_ws(&s[start..i]));
                    start = i + 1;
                }
                _ => {}
            }
        }
    }
    let tail = trim_keep_escaped_ws(&s[start..]);
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

/// Advance past a CSS backslash escape starting at byte index `backslash_idx` (where
/// `bytes[backslash_idx] == b'\\'`), returning the byte index immediately after the escape
/// (including the single trailing whitespace or `\r\n` consumed by a hex escape per CSS Syntax 3 §4.3.7).
pub fn advance_css_escape(s: &str, backslash_idx: usize) -> usize {
    let bytes = s.as_bytes();
    let mut i = backslash_idx + 1;
    if i >= bytes.len() {
        return bytes.len();
    }
    if bytes[i].is_ascii_hexdigit() {
        let mut count = 0;
        while i < bytes.len() && count < 6 && bytes[i].is_ascii_hexdigit() {
            i += 1;
            count += 1;
        }
        if i + 1 < bytes.len() && bytes[i] == b'\r' && bytes[i + 1] == b'\n' {
            i += 2;
        } else if i < bytes.len()
            && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n' | 0x0c)
        {
            i += 1;
        }
        i
    } else if let Some(ch) = s[i..].chars().next() {
        i + ch.len_utf8()
    } else {
        bytes.len()
    }
}

/// Unescapes a CSS identifier token per CSS Syntax 3 §4.3.7.
pub fn unescape_css_ident(raw: &str) -> String {
    if !raw.contains('\\') && !raw.contains('\0') {
        return raw.to_string();
    }
    let mut chars = raw.chars();
    let mut out = String::with_capacity(raw.len());
    while let Some(c) = chars.next() {
        match c {
            '\0' => out.push('\u{fffd}'),
            '\\' => match chars.next() {
                None => out.push('\u{fffd}'),
                Some('\r' | '\n' | '\x0c') => out.push('\u{fffd}'),
                Some(h) if h.is_ascii_hexdigit() => {
                    let mut val = h.to_digit(16).unwrap_or(0);
                    for _ in 1..6 {
                        let Some(next) = chars.clone().next().and_then(|d| d.to_digit(16)) else {
                            break;
                        };
                        chars.next();
                        val = val * 16 + next;
                    }
                    if chars.as_str().starts_with("\r\n") {
                        chars.next();
                        chars.next();
                    } else if chars.as_str().starts_with([' ', '\t', '\r', '\n', '\x0c']) {
                        chars.next();
                    }
                    let ch = char::from_u32(val)
                        .filter(|&ch| ch != '\0')
                        .unwrap_or('\u{fffd}');
                    out.push(ch);
                }
                Some(other) => out.push(other),
            },
            other => out.push(other),
        }
    }
    out
}

/// Serializes an unescaped CSS identifier per CSSOM §2.1 (`CSS.escape` / serialize an identifier).
pub fn serialize_css_ident(ident: &str) -> String {
    if ident == "-" {
        return "\\-".to_string();
    }
    let mut out = String::with_capacity(ident.len() + 4);
    let first_is_hyphen = ident.starts_with('-');
    for (idx, ch) in ident.chars().enumerate() {
        let code = ch as u32;
        if ch == '\0' {
            out.push('\u{fffd}');
        } else if (0x0001..=0x001F).contains(&code) || code == 0x007F {
            out.push_str(&format!("\\{:x} ", code));
        } else if idx == 0 && ch.is_ascii_digit() {
            out.push_str(&format!("\\{:x} ", code));
        } else if idx == 1 && first_is_hyphen && ch.is_ascii_digit() {
            out.push_str(&format!("\\{:x} ", code));
        } else if code >= 0x0080
            || ch == '-'
            || ch == '_'
            || ch.is_ascii_alphanumeric()
        {
            out.push(ch);
        } else {
            out.push('\\');
            out.push(ch);
        }
    }
    out
}

pub fn split_top_level_char(s: &str, sep: u8) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i = (i + 2).min(bytes.len());
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'\\' {
            i = advance_css_escape(s, i);
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth -= 1,
            c if c == sep && depth == 0 => {
                out.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(s[start..].trim());
    out
}

pub fn split_top_level_spaces(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut start: Option<usize> = None;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i = (i + 2).min(bytes.len());
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'\\' {
            if start.is_none() {
                start = Some(i);
            }
            i = advance_css_escape(s, i);
            continue;
        }
        match b {
            b'"' | b'\'' => {
                if start.is_none() {
                    start = Some(i);
                }
                quote = Some(b);
            }
            b'(' | b'[' => {
                if start.is_none() {
                    start = Some(i);
                }
                depth += 1;
            }
            b')' | b']' => {
                depth -= 1;
            }
            w if w.is_ascii_whitespace() && depth == 0 => {
                if let Some(st) = start.take() {
                    out.push(&s[st..i]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(i);
                }
            }
        }
        i += 1;
    }
    if let Some(st) = start {
        out.push(&s[st..]);
    }
    out
}

/// Consume one CSS string token and its escapes (CSS Syntax 3, 4.3).
pub(crate) fn css_string(text: &str) -> Option<(String, &str)> {
    let mut chars = text.chars();
    let quote = chars.next().filter(|c| matches!(c, '\'' | '"'))?;
    let mut result = String::new();
    while let Some(c) = chars.next() {
        match c {
            c if c == quote => return Some((result, chars.as_str())),
            '\r' | '\n' | '\x0c' => return None,
            '\0' => result.push('\u{fffd}'),
            '\\' => match chars.next()? {
                '\r' => {if chars.as_str().starts_with('\n') {chars.next();}}
                '\n' | '\x0c' => {}
                c if c.is_ascii_hexdigit() => {
                    let mut value = c.to_digit(16)?;
                    for _ in 1..6 {
                        let Some(next) = chars.clone().next().and_then(|c| c.to_digit(16)) else {break;};
                        chars.next();
                        value = value * 16 + next;
                    }
                    if chars.as_str().starts_with("\r\n") {
                        chars.next();
                        chars.next();
                    } else if chars.as_str().starts_with([' ', '\t', '\r', '\n', '\x0c']) {
                        chars.next();
                    }
                    result.push(char::from_u32(value).filter(|&c| c!='\0').unwrap_or('\u{fffd}'));
                }
                c => result.push(c),
            }
            c => result.push(c),
        }
    }
    None
}

#[test]
fn css_string_escapes_and_line_continuations() {
    assert_eq!(css_string(r#""\a0 \2022 \0000A0\0 \d800 \"\\!" and"#),
        Some(("\u{a0}\u{2022}\u{a0}\u{fffd}\u{fffd}\"\\!".into()," and")));
    assert_eq!(css_string("'a\\\r\nb'"),Some(("ab".into(),"")));
    assert!(css_string("'unterminated").is_none());
}

#[test]
fn single_dim_units_are_case_insensitive_and_keep_prefixes_intact() {
    let ctx = UnitContext {
        font_size: 20.0,
        root_font_size: 16.0,
        viewport_w: 1000.0,
        viewport_h: 500.0,
        container: Some((400.0, 300.0)),
    };
    let px = |value: &str| parse_length(value, ctx).and_then(|v| v.resolve(100.0));
    assert_eq!(px("10px"), Some(10.0));
    assert_eq!(px("1rem"), Some(16.0));
    assert_eq!(px("2em"), Some(40.0));
    assert_eq!(px("1vmin"), Some(5.0));
    assert_eq!(px("1cqmin"), Some(3.0));
    assert_eq!(px("1e3px"), Some(1000.0));
    assert_eq!(px("10PX"), Some(10.0));
    assert_eq!(px("1REM"), Some(16.0));
    assert_eq!(px("0"), Some(0.0));
    assert_eq!(px("50%"), Some(50.0));
}

#[test]
fn ascii_lower_borrows_when_already_lower_and_owns_mixed_case() {
    assert!(matches!(ascii_lower("margin-top"), std::borrow::Cow::Borrowed(_)));
    match ascii_lower("Margin-Top") {
        std::borrow::Cow::Owned(s) => assert_eq!(s, "margin-top"),
        other => panic!("expected owned lowercase, got {other:?}"),
    }
    // Non-ASCII bytes must be preserved byte-for-byte.
    assert_eq!(ascii_lower("ПРИВЕТ").as_ref(), "ПРИВЕТ");
}
