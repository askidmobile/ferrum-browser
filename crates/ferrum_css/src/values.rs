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

pub fn parse_color_themed(
    raw: &str,
    current_color: CssColor,
    dark_mode: bool,
) -> Option<CssColor> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("light-dark(") && s.ends_with(')') {
        let inner = &s["light-dark(".len()..s.len() - 1];
        let args = split_top_level_commas(inner);
        if args.len() >= 2 {
            let chosen = if dark_mode { args[1] } else { args[0] };
            return parse_color_themed(chosen, current_color, dark_mode);
        }
    }
    match lower.as_str() {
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
    parse_color(s, current_color)
}

pub fn parse_color(raw: &str, current_color: CssColor) -> Option<CssColor> {
    let s = raw.trim();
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

    let lower = s.to_ascii_lowercase();
    if let Some(inner) = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))
        .and_then(|x| x.strip_suffix(')'))
    {
        return parse_rgb_fn(inner);
    }
    if let Some(inner) = lower
        .strip_prefix("hsla(")
        .or_else(|| lower.strip_prefix("hsl("))
        .and_then(|x| x.strip_suffix(')'))
    {
        return parse_hsl_fn(inner);
    }

    named_color(&lower)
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
        _ => return None,
    };
    Some(CssColor::rgb(r, g, b))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LengthVal {
    Auto,
    None,
    Px(f32),
    Percent(f32),
    Calc { px: f32, percent: f32 },
}

impl LengthVal {
    pub fn zero() -> Self {
        Self::Px(0.0)
    }

    pub fn is_auto(self) -> bool {
        matches!(self, Self::Auto)
    }

    pub fn resolve(self, containing: f32) -> Option<f32> {
        match self {
            Self::Auto | Self::None => None,
            Self::Px(px) => Some(px),
            Self::Percent(p) => Some(containing * (p / 100.0)),
            Self::Calc { px, percent } => Some(px + containing * (percent / 100.0)),
        }
    }

    pub fn resolve_or(self, containing: f32, default: f32) -> f32 {
        self.resolve(containing).unwrap_or(default)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct UnitContext {
    pub font_size: f32,
    pub root_font_size: f32,
    pub viewport_w: f32,
    pub viewport_h: f32,
}

impl Default for UnitContext {
    fn default() -> Self {
        Self {
            font_size: 16.0,
            root_font_size: 16.0,
            viewport_w: 1280.0,
            viewport_h: 800.0,
        }
    }
}

pub fn parse_length(raw: &str, ctx: UnitContext) -> Option<LengthVal> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("auto") {
        return Some(LengthVal::Auto);
    }
    if s.eq_ignore_ascii_case("none") {
        return Some(LengthVal::None);
    }
    let lower = s.to_ascii_lowercase();
    if let Some(inner) = lower.strip_prefix("calc(").and_then(|x| x.strip_suffix(')')) {
        return parse_calc_expr(inner, ctx);
    }
    if let Some(inner) = lower.strip_prefix("min(").and_then(|x| x.strip_suffix(')')) {
        let vals: Vec<f32> = split_top_level_commas(inner)
            .into_iter()
            .filter_map(|a| parse_calc_expr(a, ctx)?.resolve(ctx.viewport_w))
            .collect();
        return vals.into_iter().reduce(f32::min).map(LengthVal::Px);
    }
    if let Some(inner) = lower.strip_prefix("max(").and_then(|x| x.strip_suffix(')')) {
        let vals: Vec<f32> = split_top_level_commas(inner)
            .into_iter()
            .filter_map(|a| parse_calc_expr(a, ctx)?.resolve(ctx.viewport_w))
            .collect();
        return vals.into_iter().reduce(f32::max).map(LengthVal::Px);
    }
    if let Some(inner) = lower.strip_prefix("clamp(").and_then(|x| x.strip_suffix(')')) {
        let vals: Vec<f32> = split_top_level_commas(inner)
            .into_iter()
            .filter_map(|a| parse_calc_expr(a, ctx)?.resolve(ctx.viewport_w))
            .collect();
        if vals.len() == 3 {
            return Some(LengthVal::Px(vals[1].clamp(vals[0], vals[2])));
        }
    }
    parse_single_dim(s, ctx)
}

pub fn parse_px(raw: &str, ctx: UnitContext) -> Option<f32> {
    match parse_length(raw, ctx)? {
        LengthVal::Px(p) => Some(p),
        LengthVal::Percent(pct) => Some(ctx.font_size * (pct / 100.0)),
        LengthVal::Calc { px, percent } => Some(px + ctx.font_size * (percent / 100.0)),
        _ => None,
    }
}

fn parse_single_dim(s: &str, ctx: UnitContext) -> Option<LengthVal> {
    let s = s.trim();
    if s == "0" || s == "0.0" || s == "-0" {
        return Some(LengthVal::Px(0.0));
    }
    if let Some(v) = s.strip_suffix('%') {
        return Some(LengthVal::Percent(v.trim().parse::<f32>().ok()?));
    }
    let lower = s.to_ascii_lowercase();
    for (unit, factor) in [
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
        ("px", 1.0),
        ("pt", 96.0 / 72.0),
        ("pc", 16.0),
        ("in", 96.0),
        ("cm", 96.0 / 2.54),
        ("mm", 96.0 / 25.4),
        ("ex", ctx.font_size * 0.5),
        ("ch", ctx.font_size * 0.52),
    ] {
        if let Some(num) = lower.strip_suffix(unit) {
            return Some(LengthVal::Px(num.trim().parse::<f32>().ok()? * factor));
        }
    }
    // CSS2.1 §4.3.2: non-zero lengths require a unit (only `0` is valid unitless)
    None
}

fn parse_calc_expr(expr: &str, ctx: UnitContext) -> Option<LengthVal> {
    // Tokenize simple linear `+` / `-` / `*` / `/` expressions of px and % terms
    let mut px_total = 0.0f32;
    let mut pct_total = 0.0f32;

    // Normalize ` + ` and ` - ` tokens (CSS requires spaces around `+`/`-` in calc)
    let mut terms: Vec<(f32, &str)> = Vec::new();
    let bytes = expr.as_bytes();
    let mut sign = 1.0f32;
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut i = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            b'+' | b'-' if depth == 0 && i > start => {
                let prev = bytes[i - 1];
                if prev.is_ascii_whitespace() || prev == b')' || prev == b'%' || prev.is_ascii_alphabetic() {
                    let part = expr[start..i].trim();
                    if !part.is_empty() {
                        terms.push((sign, part));
                    }
                    sign = if bytes[i] == b'-' { -1.0 } else { 1.0 };
                    start = i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let last = expr[start..].trim();
    if !last.is_empty() {
        terms.push((sign, last));
    }

    for (sgn, term) in terms {
        let mut t = term.trim();
        while t.starts_with('(') && t.ends_with(')') && t.len() >= 2 {
            // Only strip outer parens if they actually match each other
            let mut d = 0i32;
            let mut wraps_all = true;
            for (idx, b) in t.bytes().enumerate() {
                if b == b'(' {
                    d += 1;
                } else if b == b')' {
                    d -= 1;
                    if d == 0 && idx + 1 < t.len() {
                        wraps_all = false;
                        break;
                    }
                }
            }
            if wraps_all && d == 0 {
                t = t[1..t.len() - 1].trim();
            } else {
                break;
            }
        }
        if let Some((lhs, rhs)) = split_top_level_op(t, b'*') {
            if let Ok(mult) = rhs.trim().parse::<f32>() {
                add_dim_term(lhs, sgn * mult, ctx, &mut px_total, &mut pct_total)?;
            } else if let Ok(mult) = lhs.trim().parse::<f32>() {
                add_dim_term(rhs, sgn * mult, ctx, &mut px_total, &mut pct_total)?;
            } else {
                return None;
            }
        } else if let Some((lhs, rhs)) = split_top_level_op(t, b'/') {
            let div = rhs.trim().parse::<f32>().ok()?;
            if div.abs() > 1e-6 {
                add_dim_term(lhs, sgn / div, ctx, &mut px_total, &mut pct_total)?;
            } else {
                return None;
            }
        } else {
            add_dim_term(t, sgn, ctx, &mut px_total, &mut pct_total)?;
        }
    }

    if pct_total.abs() < 1e-6 {
        Some(LengthVal::Px(px_total))
    } else {
        Some(LengthVal::Calc {
            px: px_total,
            percent: pct_total,
        })
    }
}

fn split_top_level_op(s: &str, op: u8) -> Option<(&str, &str)> {
    let mut depth = 0i32;
    for (i, b) in s.bytes().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => depth = (depth - 1).max(0),
            c if c == op && depth == 0 => return Some((&s[..i], &s[i + 1..])),
            _ => {}
        }
    }
    None
}

fn add_dim_term(
    s: &str,
    scale: f32,
    ctx: UnitContext,
    px: &mut f32,
    pct: &mut f32,
) -> Option<()> {
    let trimmed = s.trim();
    let lower = trimmed.to_ascii_lowercase();
    let parsed = if let Some(inner) = lower.strip_prefix("calc(").and_then(|x| x.strip_suffix(')')) {
        parse_calc_expr(inner, ctx)?
    } else if lower.starts_with("min(") || lower.starts_with("max(") || lower.starts_with("clamp(") {
        parse_length(trimmed, ctx)?
    } else if let Some(inner) = trimmed
        .strip_prefix('(')
        .and_then(|x| x.strip_suffix(')'))
    {
        parse_calc_expr(inner, ctx)?
    } else {
        parse_single_dim(trimmed, ctx)?
    };
    match parsed {
        LengthVal::Px(v) => *px += v * scale,
        LengthVal::Percent(p) => *pct += p * scale,
        LengthVal::Calc { px: a, percent: b } => {
            *px += a * scale;
            *pct += b * scale;
        }
        _ => return None,
    }
    Some(())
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

#[derive(Debug, Clone, Copy)]
pub struct BoxShadow {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: CssColor,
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

fn parse_single_shadow(
    s: &str,
    ctx: UnitContext,
    current_color: CssColor,
) -> Option<BoxShadow> {
    let tokens = split_top_level_spaces(s);
    let mut inset = false;
    let mut color: Option<CssColor> = None;
    let mut nums = Vec::new();

    for tok in tokens {
        if tok.eq_ignore_ascii_case("inset") {
            inset = true;
        } else if let Some(px) = parse_px(tok, ctx) {
            nums.push(px);
        } else if let Some(c) = parse_color(tok, current_color) {
            color = Some(c);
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
        color: color.unwrap_or(CssColor::rgba(0, 0, 0, 64)),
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

pub fn split_top_level_spaces(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut start: Option<usize> = None;

    for (i, b) in s.bytes().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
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
    }
    if let Some(st) = start {
        out.push(&s[st..]);
    }
    out
}
