//! Timing functions and values shared by declarative CSS animations and
//! scripted keyframe effects. Lengths keep their percentage component until
//! the layout engine knows the actual containing box.
use crate::style::{
    ClipPath, SvgPaint, box_lengths, expand_box_4, parse_background_pos_pair_opt,
    parse_background_pos_single, parse_border_radius_lengths, parse_clip_path,
    parse_single_border_radius_length, vector,
};
use crate::values::{
    parse_color, parse_length, parse_single_shadow, split_top_level_commas, split_top_level_spaces,
};
use crate::{BgPos, BoxShadow, ComputedStyle, CssColor, IntrinsicSize, LengthVal, UnitContext};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Easing {
    #[default]
    Linear,
    Bezier(f64, f64, f64, f64),
    Steps(u32, bool),
}
impl Easing {
    pub fn parse(value: &str) -> Option<Self> {
        let s = value.trim().to_ascii_lowercase();
        Some(match s.as_str() {
            "linear" => Self::Linear,
            "ease" => Self::Bezier(0.25, 0.1, 0.25, 1.),
            "ease-in" => Self::Bezier(0.42, 0., 1., 1.),
            "ease-out" => Self::Bezier(0., 0., 0.58, 1.),
            "ease-in-out" => Self::Bezier(0.42, 0., 0.58, 1.),
            "step-start" => Self::Steps(1, true),
            "step-end" => Self::Steps(1, false),
            _ => {
                let (name, args) = s.strip_suffix(')')?.split_once('(')?;
                let args = split_top_level_commas(args);
                match (name, args.as_slice()) {
                    ("cubic-bezier", [a, b, c, d]) => {
                        let (a, b, c, d) = (
                            a.trim().parse::<f64>().ok()?,
                            b.trim().parse::<f64>().ok()?,
                            c.trim().parse::<f64>().ok()?,
                            d.trim().parse::<f64>().ok()?,
                        );
                        if !(0.0..=1.).contains(&a)
                            || !(0.0..=1.).contains(&c)
                            || !b.is_finite()
                            || !d.is_finite()
                        {
                            return None;
                        }
                        Self::Bezier(a, b, c, d)
                    }
                    ("steps", [n]) | ("steps", [n, _]) => {
                        let n = n.trim().parse::<u32>().ok()?;
                        if n == 0 {
                            return None;
                        }
                        let start = match args.get(1).map(|x| x.trim()).unwrap_or("end") {
                            "jump-start" | "start" => true,
                            "jump-end" | "end" => false,
                            _ => return None,
                        };
                        Self::Steps(n, start)
                    }
                    _ => return None,
                }
            }
        })
    }
    pub fn at(self, x: f64) -> f64 {
        match self {
            Self::Linear => x,
            Self::Steps(n, start) => {
                ((x * n as f64).floor() + u8::from(start) as f64).clamp(0., n as f64) / n as f64
            }
            Self::Bezier(a, b, c, d) => {
                if x <= 0. || x >= 1. {
                    return x;
                }
                let curve =
                    |v: f64, p: f64, q: f64| 3. * v * (1. - v) * ((1. - v) * p + v * q) + v * v * v;
                let (mut lo, mut hi) = (0., 1.);
                for _ in 0..22 {
                    let mid = (lo + hi) * 0.5;
                    if curve(mid, a, c) < x {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                curve((lo + hi) * 0.5, b, d)
            }
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Timing {
    pub delay: f64,
    pub duration: f64,
    pub end_delay: f64,
    pub iterations: f64,
    pub iteration_start: f64,
    pub fill: String,
    pub direction: String,
    pub easing: String,
}
impl Default for Timing {
    fn default() -> Self {
        Self {
            delay: 0.,
            duration: 0.,
            end_delay: 0.,
            iterations: 1.,
            iteration_start: 0.,
            fill: "auto".into(),
            direction: "normal".into(),
            easing: "linear".into(),
        }
    }
}
impl Timing {
    pub fn active(&self) -> f64 {
        if self.duration == 0. || self.iterations == 0. {
            0.
        } else {
            self.duration * self.iterations
        }
    }
    pub fn end(&self) -> f64 {
        (self.delay + self.active() + self.end_delay).max(0.)
    }
    pub fn sample(&self, time: f64) -> Option<(f64, f64)> {
        let active = self.active();
        let before = time < self.delay.min(self.end()).max(0.);
        let after = time >= (self.delay + active).min(self.end()).max(0.);
        if before && self.fill != "backwards" && self.fill != "both"
            || after && self.fill != "forwards" && self.fill != "both"
        {
            return None;
        }
        let pos = if self.duration == 0. {
            if before { 0. } else { self.iterations }
        } else {
            (time - self.delay).clamp(0., active) / self.duration
        };
        let fraction = pos + self.iteration_start;
        let mut i = fraction.floor();
        let mut p = fraction - i;
        if pos >= self.iterations && p == 0. && self.iterations != 0. {
            i -= 1.;
            p = 1.;
        }
        if !p.is_finite() {
            p = 1.;
        }
        let reverse = match self.direction.as_str() {
            "reverse" => true,
            "alternate" => i % 2. == 1.,
            "alternate-reverse" => i % 2. == 0.,
            _ => false,
        };
        if reverse {
            p = 1. - p;
        }
        Some((Easing::parse(&self.easing).unwrap_or_default().at(p), i))
    }

    /// Samples a scroll-driven animation. `progress` is the active-range
    /// progress (0 = range start, 1 = range end, outside values select the
    /// before/after fill phases); `delay`/`duration` are ignored because the
    /// timeline position replaces elapsed time.
    pub fn sample_range(&self, progress: f64) -> Option<(f64, f64)> {
        let before = progress < 0.0;
        let after = progress > 1.0;
        if before && self.fill != "backwards" && self.fill != "both"
            || after && self.fill != "forwards" && self.fill != "both"
        {
            return None;
        }
        let iterations = if self.iterations.is_finite() {
            self.iterations.max(0.0)
        } else {
            1.0
        };
        if iterations == 0.0 {
            return None;
        }
        let pos = progress.clamp(0.0, 1.0) * iterations;
        let fraction = pos + self.iteration_start;
        let mut i = fraction.floor();
        let mut p = fraction - i;
        if pos >= iterations && p == 0.0 {
            i -= 1.0;
            p = 1.0;
        }
        if !p.is_finite() {
            p = 1.0;
        }
        let reverse = match self.direction.as_str() {
            "reverse" => true,
            "alternate" => i % 2. == 1.,
            "alternate-reverse" => i % 2. == 0.,
            _ => false,
        };
        if reverse {
            p = 1.0 - p;
        }
        Some((Easing::parse(&self.easing).unwrap_or_default().at(p), i))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub offset: f64,
    pub easing: String,
    pub values: Vec<(String, String)>,
}
impl Frame {
    pub fn new(offset: f64) -> Self {
        Self {
            offset,
            easing: "linear".into(),
            values: Vec::new(),
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Scalar(f32),
    Color(CssColor),
    Color4([CssColor; 4]),
    SvgPaint(SvgPaint, CssColor),
    Radii([LengthVal; 4]),
    Length(LengthVal),
    BgPosAxis(Vec<BgPos>),
    BgPosList(Vec<(BgPos, BgPos)>),
    BoxShadows(Vec<BoxShadow>),
    Filter(Option<crate::effects::Filters>),
    ClipPath(Option<ClipPath>),
    Transform(crate::transform::List),
    Hidden(bool),
    Display(crate::Display),
    Custom(String),
}

fn split_custom_number(raw: &str) -> Option<(f64, &str)> {
    let s = raw.trim();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let digits = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
    }
    if i == digits {
        return None;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let save = i;
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let exp_digits = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_digits {
            i = save;
        }
    }
    let value: f64 = s[..i].parse().ok()?;
    if !value.is_finite() {
        return None;
    }
    Some((value, s[i..].trim()))
}

fn format_custom_number(value: f64) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    let rounded = (value * 1_000_000.0).round() / 1_000_000.0;
    if rounded.fract() == 0.0 && rounded.abs() < 1e15 {
        format!("{}", rounded as i64)
    } else {
        format!("{rounded}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CustomInterp {
    Discrete,
    Continuous,
    Integer,
}

fn interpolate_custom(a: &str, b: &str, p: f32, integer: bool) -> String {
    if p <= 0.0 {
        return a.to_owned();
    }
    if p >= 1.0 {
        return b.to_owned();
    }
    if let (Some((x, ux)), Some((y, uy))) = (split_custom_number(a), split_custom_number(b))
        && ux.eq_ignore_ascii_case(uy)
    {
        let mut mixed = x + (y - x) * p as f64;
        if integer && ux.is_empty() {
            mixed = mixed.round();
        }
        return format!("{}{ux}", format_custom_number(mixed));
    }
    if let (Some(ca), Some(cb)) = (
        parse_color(a, CssColor::BLACK),
        parse_color(b, CssColor::BLACK),
    ) {
        let c = mix_color(ca, cb, p);
        return if c.a == 255 {
            format!("rgb({}, {}, {})", c.r, c.g, c.b)
        } else {
            let alpha = (c.a as f32 / 255.0 * 1000.0).round() / 1000.0;
            format!("rgba({}, {}, {}, {})", c.r, c.g, c.b, alpha)
        };
    }
    if p < 0.5 {
        a.to_owned()
    } else {
        b.to_owned()
    }
}
fn mix(a: f32, b: f32, p: f32) -> f32 {
    a + (b - a) * p
}
fn clamp_non_negative_length(v: LengthVal) -> LengthVal {
    match v {
        LengthVal::Px(n) => LengthVal::Px(n.max(0.0)),
        LengthVal::Percent(n) => LengthVal::Percent(n.max(0.0)),
        other => other,
    }
}
fn lcm_capped(a: usize, b: usize) -> usize {
    if a == 0 || b == 0 {
        return 0;
    }
    let (mut x, mut y) = (a, b);
    while y != 0 {
        let r = x % y;
        x = y;
        y = r;
    }
    let cap = a.max(b).max(256);
    (a / x).saturating_mul(b).min(cap)
}
pub(crate) fn length(a: LengthVal, b: LengthVal, p: f32) -> LengthVal {
    let parts = |v| match v {
        LengthVal::Px(x) => Some((x, 0.)),
        LengthVal::Percent(y) => Some((0., y)),
        LengthVal::Calc { px, percent } => Some((px, percent)),
        _ => None,
    };
    match (parts(a.clone()), parts(b.clone())) {
        (Some((x, y)), Some((u, v))) => {
            let (px, percent) = (mix(x, u, p), mix(y, v, p));
            if percent == 0. {
                LengthVal::Px(px)
            } else if px == 0. {
                LengthVal::Percent(percent)
            } else {
                LengthVal::Calc { px, percent }
            }
        }
        _ => {
            if p < 0.5 {
                a
            } else {
                b
            }
        }
    }
}
pub(crate) fn mix_color(a: CssColor, b: CssColor, p: f32) -> CssColor {
    // Premultiplied components avoid a dark fringe on transparent endpoints.
    let alpha = mix(a.a as f32, b.a as f32, p);
    if alpha <= 0. {
        return CssColor::TRANSPARENT;
    }
    let c =
        |x: u8, y: u8| (mix(x as f32 * a.a as f32, y as f32 * b.a as f32, p) / alpha).round() as u8;
    CssColor::rgba(c(a.r, b.r), c(a.g, b.g), c(a.b, b.b), alpha.round() as u8)
}
fn mix_bg_pos(a: BgPos, b: BgPos, p: f32) -> BgPos {
    let parts = |pos: BgPos| match pos {
        BgPos::Px(x) => (x, 0.0),
        BgPos::Ratio(r) => (0.0, r),
        BgPos::Calc { px, ratio } => (px, ratio),
    };
    let (ax, ar) = parts(a);
    let (bx, br) = parts(b);
    let px = mix(ax, bx, p);
    let ratio = mix(ar, br, p);
    if ratio.abs() < 1e-6 {
        BgPos::Px(px)
    } else if px.abs() < 1e-6 {
        BgPos::Ratio(ratio)
    } else {
        BgPos::Calc { px, ratio }
    }
}
fn mix_box_shadows(a: Vec<BoxShadow>, b: Vec<BoxShadow>, p: f32) -> Vec<BoxShadow> {
    if a.is_empty() && b.is_empty() {
        return Vec::new();
    }
    let len = a.len().max(b.len());
    let mut out = Vec::with_capacity(len);
    let zero_for = |inset: bool| BoxShadow {
        offset_x: 0.0,
        offset_y: 0.0,
        blur: 0.0,
        spread: 0.0,
        color: CssColor::TRANSPARENT,
        current_color: false,
        inset,
    };
    for i in 0..len {
        let sa = a.get(i).copied();
        let sb = b.get(i).copied();
        let (x, y) = match (sa, sb) {
            (Some(x), Some(y)) => {
                if x.inset != y.inset {
                    return if p < 0.5 { a } else { b };
                }
                (x, y)
            }
            (Some(x), None) => (x, zero_for(x.inset)),
            (None, Some(y)) => (zero_for(y.inset), y),
            (None, None) => unreachable!(),
        };
        out.push(BoxShadow {
            offset_x: mix(x.offset_x, y.offset_x, p),
            offset_y: mix(x.offset_y, y.offset_y, p),
            blur: mix(x.blur, y.blur, p).max(0.0),
            spread: mix(x.spread, y.spread, p),
            color: mix_color(x.color, y.color, p),
            current_color: x.current_color && y.current_color,
            inset: x.inset,
        });
    }
    out
}
fn mix_clip_path(a: Option<ClipPath>, b: Option<ClipPath>, p: f32) -> Option<ClipPath> {
    match (a, b) {
        (
            Some(ClipPath::Inset {
                edges: ea,
                round: ra,
            }),
            Some(ClipPath::Inset {
                edges: eb,
                round: rb,
            }),
        ) => Some(ClipPath::Inset {
            edges: [
                length(ea[0].clone(), eb[0].clone(), p),
                length(ea[1].clone(), eb[1].clone(), p),
                length(ea[2].clone(), eb[2].clone(), p),
                length(ea[3].clone(), eb[3].clone(), p),
            ],
            round: [
                clamp_non_negative_length(length(ra[0].clone(), rb[0].clone(), p)),
                clamp_non_negative_length(length(ra[1].clone(), rb[1].clone(), p)),
                clamp_non_negative_length(length(ra[2].clone(), rb[2].clone(), p)),
                clamp_non_negative_length(length(ra[3].clone(), rb[3].clone(), p)),
            ],
        }),
        (
            Some(ClipPath::Circle {
                radius: ra,
                cx: cxa,
                cy: cya,
            }),
            Some(ClipPath::Circle {
                radius: rb,
                cx: cxb,
                cy: cyb,
            }),
        ) => Some(ClipPath::Circle {
            radius: length(ra, rb, p),
            cx: length(cxa, cxb, p),
            cy: length(cya, cyb, p),
        }),
        (
            Some(ClipPath::Polygon {
                evenodd: ea,
                points: pa,
            }),
            Some(ClipPath::Polygon {
                evenodd: eb,
                points: pb,
            }),
        ) if ea == eb && pa.len() == pb.len() => Some(ClipPath::Polygon {
            evenodd: ea,
            points: pa
                .into_iter()
                .zip(pb)
                .map(|((ax, ay), (bx, by))| (length(ax, bx, p), length(ay, by, p)))
                .collect(),
        }),
        (a, b) => {
            if p < 0.5 {
                a
            } else {
                b
            }
        }
    }
}
macro_rules! lengths {
    ($name:expr,$s:expr,$bind:ident,$body:expr,$other:expr,$($borrow:tt)*)=>{{
        let $bind=match $name {
            "width"=>$($borrow)* $s.width,"height"=>$($borrow)* $s.height,
            "min-width"=>$($borrow)* $s.min_width, "max-width"=>$($borrow)* $s.max_width,
            "min-height"=>$($borrow)* $s.min_height, "max-height"=>$($borrow)* $s.max_height,
            "left"=>$($borrow)* $s.left, "right"=>$($borrow)* $s.right,"top"=>$($borrow)* $s.top,"bottom"=>$($borrow)* $s.bottom,
            "margin-left"=>$($borrow)* $s.margin_left,"margin-right"=>$($borrow)* $s.margin_right,
            "margin-top"=>$($borrow)* $s.margin_top,"margin-bottom"=>$($borrow)* $s.margin_bottom,
            "padding-left"=>$($borrow)* $s.padding_left,"padding-right"=>$($borrow)* $s.padding_right,
            "padding-top"=>$($borrow)* $s.padding_top,"padding-bottom"=>$($borrow)* $s.padding_bottom,
            _=>return $other
        };
        $body
    }};
}
impl Value {
    pub fn read(name: &str, s: &ComputedStyle) -> Option<Self> {
        let name = name.strip_prefix("-webkit-").unwrap_or(name);
        if name.starts_with("--") {
            return Some(Self::Custom(s.custom_props.get(name)?.to_owned()));
        }
        Some(match name {
            "opacity" => Self::Scalar(s.opacity),
            "font-size" => Self::Scalar(s.font_size),
            "fill-opacity" => Self::Scalar(s.vector_style().fill_opacity.unwrap_or(1.0)),
            "stroke-opacity" => Self::Scalar(s.vector_style().stroke_opacity.unwrap_or(1.0)),
            "border-top-left-radius" => Self::Length(s.border_radius_len[0].clone()),
            "border-top-right-radius" => Self::Length(s.border_radius_len[1].clone()),
            "border-bottom-right-radius" => Self::Length(s.border_radius_len[2].clone()),
            "border-bottom-left-radius" => Self::Length(s.border_radius_len[3].clone()),
            "border-radius" => Self::Radii(s.border_radius_len.clone()),
            "color" => Self::Color(s.color),
            "background-color" | "background" => Self::Color(s.background_color),
            "border-top-color" => Self::Color(s.border_top_color),
            "border-right-color" => Self::Color(s.border_right_color),
            "border-bottom-color" => Self::Color(s.border_bottom_color),
            "border-left-color" => Self::Color(s.border_left_color),
            "border-color" => Self::Color4([
                s.border_top_color,
                s.border_right_color,
                s.border_bottom_color,
                s.border_left_color,
            ]),
            "fill" => {
                if s.vector_style().fill_url.is_some() {
                    return None;
                }
                match s.fill {
                    SvgPaint::Color(c) => Self::SvgPaint(SvgPaint::Color(c), c),
                    SvgPaint::CurrentColor => Self::SvgPaint(SvgPaint::CurrentColor, s.color),
                    SvgPaint::Unspecified => {
                        Self::SvgPaint(SvgPaint::Color(CssColor::BLACK), CssColor::BLACK)
                    }
                }
            }
            "stroke" => {
                if s.vector_style().stroke_url.is_some() {
                    return None;
                }
                match s.stroke {
                    SvgPaint::Color(c) => Self::SvgPaint(SvgPaint::Color(c), c),
                    SvgPaint::CurrentColor => Self::SvgPaint(SvgPaint::CurrentColor, s.color),
                    SvgPaint::Unspecified => Self::SvgPaint(
                        SvgPaint::Color(CssColor::TRANSPARENT),
                        CssColor::TRANSPARENT,
                    ),
                }
            }
            "stroke-dashoffset" => Self::Length(
                s.vector_style()
                    .stroke_dashoffset
                    .clone()
                    .unwrap_or(LengthVal::Px(0.0)),
            ),
            "stroke-width" => Self::Length(
                s.vector_style()
                    .stroke_width
                    .clone()
                    .unwrap_or(LengthVal::Px(1.0)),
            ),
            "background-position" => {
                if !s.background_layers.is_empty() {
                    Self::BgPosList(
                        s.background_layers
                            .iter()
                            .map(|l| (l.pos_x, l.pos_y))
                            .collect(),
                    )
                } else {
                    Self::BgPosList(vec![(s.background_pos_x, s.background_pos_y)])
                }
            }
            "background-position-x" => {
                if !s.background_layers.is_empty() {
                    Self::BgPosAxis(s.background_layers.iter().map(|l| l.pos_x).collect())
                } else {
                    Self::BgPosAxis(vec![s.background_pos_x])
                }
            }
            "background-position-y" => {
                if !s.background_layers.is_empty() {
                    Self::BgPosAxis(s.background_layers.iter().map(|l| l.pos_y).collect())
                } else {
                    Self::BgPosAxis(vec![s.background_pos_y])
                }
            }
            "box-shadow" => Self::BoxShadows(s.box_shadows.clone()),
            "filter" => Self::Filter(s.filters.clone()),
            "clip-path" => Self::ClipPath(s.clip_path.as_deref().cloned()),
            "visibility" => Self::Hidden(s.visibility_hidden),
            "display" => Self::Display(s.display),
            "transform" | "translate" | "rotate" | "scale" => {
                Self::Transform(s.transforms.get(name).clone())
            }
            _ => {
                lengths!(name, s, slot, Self::Length(slot.clone()), None,&)
            }
        })
    }
    pub fn parse(name: &str, raw: &str, s: &ComputedStyle, ctx: UnitContext) -> Option<Self> {
        let name = name.strip_prefix("-webkit-").unwrap_or(name);
        let v = raw.trim();
        if name.starts_with("--") {
            return Some(Self::Custom(v.to_owned()));
        }
        Some(match name {
            "opacity" | "fill-opacity" | "stroke-opacity" => {
                let n = if let Some(value) = v.strip_suffix('%') {
                    value.parse::<f32>().ok()? / 100.
                } else {
                    v.parse().ok()?
                };
                if !n.is_finite() {
                    return None;
                }
                Self::Scalar(n)
            }
            "font-size" => Self::Scalar(parse_length(v, ctx)?.resolve(s.font_size)?),
            "border-top-left-radius"
            | "border-top-right-radius"
            | "border-bottom-right-radius"
            | "border-bottom-left-radius" => {
                Self::Length(parse_single_border_radius_length(v, ctx)?)
            }
            "border-radius" => Self::Radii(parse_border_radius_lengths(v, ctx)?),
            "color"
            | "background-color"
            | "background"
            | "border-top-color"
            | "border-right-color"
            | "border-bottom-color"
            | "border-left-color" => Self::Color(parse_color(v, s.color)?),
            "border-color" => {
                let toks = split_top_level_spaces(v);
                if toks.is_empty() || toks.len() > 4 {
                    return None;
                }
                let mut cols = Vec::with_capacity(toks.len());
                for tok in toks {
                    cols.push(parse_color(tok, s.color)?);
                }
                Self::Color4(expand_box_4(&cols)?)
            }
            "fill" | "stroke" => {
                if v.eq_ignore_ascii_case("none") {
                    Self::SvgPaint(
                        SvgPaint::Color(CssColor::TRANSPARENT),
                        CssColor::TRANSPARENT,
                    )
                } else if v.eq_ignore_ascii_case("currentcolor") {
                    Self::SvgPaint(SvgPaint::CurrentColor, s.color)
                } else {
                    let c = parse_color(v, s.color)?;
                    Self::SvgPaint(SvgPaint::Color(c), c)
                }
            }
            "stroke-dashoffset" => Self::Length(vector::parse_svg_length(v, ctx, true)?),
            "stroke-width" => Self::Length(vector::parse_svg_length(v, ctx, false)?),
            "background-position" => {
                let parts = split_top_level_commas(v);
                if parts.is_empty() {
                    return None;
                }
                let mut pairs = Vec::with_capacity(parts.len());
                for part in parts {
                    pairs.push(parse_background_pos_pair_opt(part, ctx)?);
                }
                Self::BgPosList(pairs)
            }
            "background-position-x" => {
                let parts = split_top_level_commas(v);
                if parts.is_empty() {
                    return None;
                }
                let mut vals = Vec::with_capacity(parts.len());
                for part in parts {
                    vals.push(parse_background_pos_single(part, ctx, true)?);
                }
                Self::BgPosAxis(vals)
            }
            "background-position-y" => {
                let parts = split_top_level_commas(v);
                if parts.is_empty() {
                    return None;
                }
                let mut vals = Vec::with_capacity(parts.len());
                for part in parts {
                    vals.push(parse_background_pos_single(part, ctx, false)?);
                }
                Self::BgPosAxis(vals)
            }
            "box-shadow" => {
                if v.eq_ignore_ascii_case("none") {
                    Self::BoxShadows(Vec::new())
                } else {
                    let items = split_top_level_commas(v);
                    if items.is_empty() {
                        return None;
                    }
                    let mut out = Vec::with_capacity(items.len());
                    for item in items {
                        out.push(parse_single_shadow(item, ctx, s.color)?);
                    }
                    Self::BoxShadows(out)
                }
            }
            "filter" => {
                if v.eq_ignore_ascii_case("none") {
                    Self::Filter(None)
                } else {
                    Self::Filter(Some(crate::effects::parse(v, s.color, ctx)?))
                }
            }
            "clip-path" => {
                if v.eq_ignore_ascii_case("none") {
                    Self::ClipPath(None)
                } else {
                    Self::ClipPath(Some(parse_clip_path(&v.to_ascii_lowercase(), ctx)?))
                }
            }
            "visibility" => Self::Hidden(matches!(v, "hidden" | "collapse")),
            "display" => Self::Display(crate::Display::parse(v)?),
            "transform" | "translate" | "rotate" | "scale" => {
                Self::Transform(crate::transform::List::parse(name, v, ctx)?)
            }
            _ => Self::Length(parse_length(v, ctx)?),
        })
    }
    pub fn interpolate(self, b: Self, p: f32) -> Self {
        if p <= 0. {
            return self;
        }
        if p >= 1. {
            return b;
        }
        match (self, b) {
            (Self::Scalar(x), Self::Scalar(y)) => Self::Scalar(mix(x, y, p)),
            (Self::Color(x), Self::Color(y)) => Self::Color(mix_color(x, y, p)),
            (Self::Color4(a), Self::Color4(b)) => Self::Color4([
                mix_color(a[0], b[0], p),
                mix_color(a[1], b[1], p),
                mix_color(a[2], b[2], p),
                mix_color(a[3], b[3], p),
            ]),
            (Self::SvgPaint(pa, ca), Self::SvgPaint(pb, cb)) => {
                if pa == SvgPaint::CurrentColor && pb == SvgPaint::CurrentColor {
                    Self::SvgPaint(SvgPaint::CurrentColor, mix_color(ca, cb, p))
                } else {
                    let c = mix_color(ca, cb, p);
                    Self::SvgPaint(SvgPaint::Color(c), c)
                }
            }
            (Self::Radii([a0, a1, a2, a3]), Self::Radii([b0, b1, b2, b3])) => Self::Radii([
                clamp_non_negative_length(length(a0, b0, p)),
                clamp_non_negative_length(length(a1, b1, p)),
                clamp_non_negative_length(length(a2, b2, p)),
                clamp_non_negative_length(length(a3, b3, p)),
            ]),
            (Self::Length(x), Self::Length(y)) => Self::Length(length(x, y, p)),
            (Self::BgPosAxis(a), Self::BgPosAxis(b)) => {
                if a.is_empty() || b.is_empty() {
                    if p < 0.5 {
                        Self::BgPosAxis(a)
                    } else {
                        Self::BgPosAxis(b)
                    }
                } else {
                    let len = lcm_capped(a.len(), b.len());
                    let mut out = Vec::with_capacity(len);
                    for i in 0..len {
                        out.push(mix_bg_pos(a[i % a.len()], b[i % b.len()], p));
                    }
                    Self::BgPosAxis(out)
                }
            }
            (Self::BgPosList(a), Self::BgPosList(b)) => {
                if a.is_empty() || b.is_empty() {
                    if p < 0.5 {
                        Self::BgPosList(a)
                    } else {
                        Self::BgPosList(b)
                    }
                } else {
                    let len = lcm_capped(a.len(), b.len());
                    let mut out = Vec::with_capacity(len);
                    for i in 0..len {
                        let (ax, ay) = a[i % a.len()];
                        let (bx, by) = b[i % b.len()];
                        out.push((mix_bg_pos(ax, bx, p), mix_bg_pos(ay, by, p)));
                    }
                    Self::BgPosList(out)
                }
            }
            (Self::BoxShadows(a), Self::BoxShadows(b)) => {
                Self::BoxShadows(mix_box_shadows(a, b, p))
            }
            (Self::Filter(a), Self::Filter(b)) => {
                Self::Filter(crate::effects::interpolate(a.as_ref(), b.as_ref(), p))
            }
            (Self::ClipPath(a), Self::ClipPath(b)) => Self::ClipPath(mix_clip_path(a, b, p)),
            (Self::Transform(a), Self::Transform(b)) => Self::Transform(a.interpolate(&b, p)),
            (Self::Hidden(x), Self::Hidden(y)) => Self::Hidden(x && y),
            (Self::Custom(a), Self::Custom(b)) => Self::Custom(interpolate_custom(&a, &b, p, false)),
            (Self::Display(a), Self::Display(b)) => {
                if a == crate::Display::None && b != crate::Display::None {
                    if p > 0.0 {
                        Self::Display(b)
                    } else {
                        Self::Display(a)
                    }
                } else if a != crate::Display::None && b == crate::Display::None {
                    if p < 1.0 {
                        Self::Display(a)
                    } else {
                        Self::Display(b)
                    }
                } else if p < 0.5 {
                    Self::Display(a)
                } else {
                    Self::Display(b)
                }
            }
            (x, y) => {
                if p < 0.5 {
                    x
                } else {
                    y
                }
            }
        }
    }
    pub fn apply(self, name: &str, s: &mut ComputedStyle) {
        let name = name.strip_prefix("-webkit-").unwrap_or(name);
        match (name, self) {
            (n, Self::Custom(value)) if n.starts_with("--") => {
                s.custom_props.set(n, &value);
            }
            ("opacity", Self::Scalar(n)) => s.opacity = n.clamp(0., 1.),
            ("font-size", Self::Scalar(n)) => s.font_size = n.max(0.),
            ("fill-opacity", Self::Scalar(n)) => s.set_fill_opacity(n),
            ("stroke-opacity", Self::Scalar(n)) => s.set_stroke_opacity(n),
            ("border-top-left-radius", Self::Length(r)) => {
                s.set_border_radius_corner(0, clamp_non_negative_length(r));
            }
            ("border-top-right-radius", Self::Length(r)) => {
                s.set_border_radius_corner(1, clamp_non_negative_length(r));
            }
            ("border-bottom-right-radius", Self::Length(r)) => {
                s.set_border_radius_corner(2, clamp_non_negative_length(r));
            }
            ("border-bottom-left-radius", Self::Length(r)) => {
                s.set_border_radius_corner(3, clamp_non_negative_length(r));
            }
            ("border-radius", Self::Radii(r)) => {
                s.set_border_radius(r.map(clamp_non_negative_length));
            }
            ("color", Self::Color(c)) => s.color = c,
            ("background" | "background-color", Self::Color(c)) => s.background_color = c,
            ("border-top-color", Self::Color(c)) => {
                s.border_top_color = c;
                s.border_current_color[0] = false;
            }
            ("border-right-color", Self::Color(c)) => {
                s.border_right_color = c;
                s.border_current_color[1] = false;
            }
            ("border-bottom-color", Self::Color(c)) => {
                s.border_bottom_color = c;
                s.border_current_color[2] = false;
            }
            ("border-left-color", Self::Color(c)) => {
                s.border_left_color = c;
                s.border_current_color[3] = false;
            }
            ("border-color", Self::Color(c)) => {
                s.border_top_color = c;
                s.border_right_color = c;
                s.border_bottom_color = c;
                s.border_left_color = c;
                s.border_current_color = [false; 4];
            }
            ("border-color", Self::Color4([t, r, b, l])) => {
                s.border_top_color = t;
                s.border_right_color = r;
                s.border_bottom_color = b;
                s.border_left_color = l;
                s.border_current_color = [false; 4];
            }
            ("fill", Self::SvgPaint(paint, _)) => {
                s.fill = paint;
                s.set_fill_url(None);
            }
            ("stroke", Self::SvgPaint(paint, _)) => {
                s.stroke = paint;
                s.set_stroke_url(None);
            }
            ("fill", Self::Color(c)) => {
                s.fill = SvgPaint::Color(c);
                s.set_fill_url(None);
            }
            ("stroke", Self::Color(c)) => {
                s.stroke = SvgPaint::Color(c);
                s.set_stroke_url(None);
            }
            ("stroke-dashoffset", Self::Length(v)) => s.set_stroke_dashoffset(v),
            ("stroke-width", Self::Length(v)) => s.set_stroke_width(v),
            ("background-position", Self::BgPosList(pairs)) => {
                if let Some(&(x, y)) = pairs.first() {
                    s.background_pos_x = x;
                    s.background_pos_y = y;
                    if !s.background_layers.is_empty() {
                        for (i, layer) in s.background_layers.iter_mut().enumerate() {
                            let (px, py) = pairs[i % pairs.len()];
                            layer.pos_x = px;
                            layer.pos_y = py;
                        }
                    }
                }
            }
            ("background-position-x", Self::BgPosAxis(vals)) => {
                if let Some(&first) = vals.first() {
                    s.background_pos_x = first;
                    for (i, layer) in s.background_layers.iter_mut().enumerate() {
                        layer.pos_x = vals[i % vals.len()];
                    }
                }
            }
            ("background-position-y", Self::BgPosAxis(vals)) => {
                if let Some(&first) = vals.first() {
                    s.background_pos_y = first;
                    for (i, layer) in s.background_layers.iter_mut().enumerate() {
                        layer.pos_y = vals[i % vals.len()];
                    }
                }
            }
            ("box-shadow", Self::BoxShadows(list)) => s.box_shadows = list,
            ("filter", Self::Filter(f)) => s.filters = f,
            ("clip-path", Self::ClipPath(cp)) => match cp {
                Some(shape) => {
                    s.has_clip_path = true;
                    s.clip_inset = shape.as_inset().map(Box::new);
                    s.clip_path = Some(Box::new(shape));
                }
                None => {
                    s.has_clip_path = false;
                    s.clip_inset = None;
                    s.clip_path = None;
                }
            },
            ("visibility", Self::Hidden(v)) => s.visibility_hidden = v,
            ("display", Self::Display(d)) => s.display = d,
            (_, Self::Transform(list)) => s.transforms.set(name, list),
            (_, Self::Length(v)) => {
                match name {
                    "width" => {
                        s.width_intrinsic = IntrinsicSize::None;
                        s.set_sizing_fn("width", None);
                    }
                    "min-width" => {
                        s.min_width_intrinsic = IntrinsicSize::None;
                        s.set_sizing_fn("min-width", None);
                    }
                    "max-width" => {
                        s.max_width_intrinsic = IntrinsicSize::None;
                        s.set_sizing_fn("max-width", None);
                    }
                    "height" => {
                        s.height_intrinsic = IntrinsicSize::None;
                        s.set_sizing_fn("height", None);
                    }
                    "min-height" => {
                        s.min_height_intrinsic = IntrinsicSize::None;
                        s.set_sizing_fn("min-height", None);
                    }
                    "max-height" => {
                        s.max_height_intrinsic = IntrinsicSize::None;
                        s.set_sizing_fn("max-height", None);
                    }
                    _ => {}
                }
                lengths!(name, s, slot, *slot = v, (), &mut)
            }
            _ => {}
        }
    }
}
fn insert_frame_property<'a>(
    frame_vals: &mut std::collections::BTreeMap<&'a str, Value>,
    custom_interp: &mut std::collections::BTreeMap<&'a str, CustomInterp>,
    name: &'a str,
    raw: &str,
    style: &ComputedStyle,
    ctx: UnitContext,
    resolve_custom: Option<&dyn Fn(&str, &str, UnitContext) -> Option<(String, CustomInterp)>>,
) {
    let resolved = style.custom_props.substitute(raw);
    if name.starts_with("--") {
        let (computed, mode) = match resolve_custom {
            Some(resolve) => match resolve(name, &resolved, ctx) {
                Some(pair) => pair,
                None => return,
            },
            None => (resolved.into_owned(), CustomInterp::Discrete),
        };
        let entry = custom_interp.entry(name).or_insert(CustomInterp::Discrete);
        if *entry == CustomInterp::Discrete || mode == CustomInterp::Integer {
            *entry = mode;
        }
        frame_vals.insert(name, Value::Custom(computed));
        return;
    }
    match name {
        "margin" | "padding" | "inset" => {
            if let Some(parts) = box_lengths(&resolved, ctx, 4, name == "padding")
                && let Some([t, r, b, l]) = expand_box_4(&parts)
            {
                let keys: [&'static str; 4] = match name {
                    "margin" => ["margin-top", "margin-right", "margin-bottom", "margin-left"],
                    "padding" => [
                        "padding-top",
                        "padding-right",
                        "padding-bottom",
                        "padding-left",
                    ],
                    _ => ["top", "right", "bottom", "left"],
                };
                for (k, val) in keys.into_iter().zip([t, r, b, l]) {
                    frame_vals.insert(k, Value::Length(val));
                }
            }
        }
        "border-color" => {
            if let Some(Value::Color4([t, r, b, l])) = Value::parse(name, &resolved, style, ctx) {
                for (k, c) in [
                    ("border-top-color", t),
                    ("border-right-color", r),
                    ("border-bottom-color", b),
                    ("border-left-color", l),
                ] {
                    frame_vals.insert(k, Value::Color(c));
                }
            }
        }
        "border-radius" => {
            if let Some(Value::Radii([tl, tr, br, bl])) = Value::parse(name, &resolved, style, ctx) {
                for (k, r) in [
                    ("border-top-left-radius", tl),
                    ("border-top-right-radius", tr),
                    ("border-bottom-right-radius", br),
                    ("border-bottom-left-radius", bl),
                ] {
                    frame_vals.insert(k, Value::Length(r));
                }
            }
        }
        "background-position" => {
            if let Some(Value::BgPosList(pairs)) = Value::parse(name, &resolved, style, ctx) {
                let xs: Vec<BgPos> = pairs.iter().map(|&(x, _)| x).collect();
                let ys: Vec<BgPos> = pairs.iter().map(|&(_, y)| y).collect();
                frame_vals.insert("background-position-x", Value::BgPosAxis(xs));
                frame_vals.insert("background-position-y", Value::BgPosAxis(ys));
            }
        }
        _ => {
            if let Some(v) = Value::parse(name, &resolved, style, ctx) {
                frame_vals.insert(name, v);
            }
        }
    }
}
/// Each property has an independent set of offsets. Missing start/end
/// values refer to the underlying style at the time of sampling.
pub fn sample(
    frames: &[Frame],
    progress: f64,
    style: &ComputedStyle,
    ctx: UnitContext,
    default_easing: Option<&str>,
) -> Vec<(String, Value)> {
    sample_with_registry(frames, progress, style, ctx, default_easing, None)
}

/// Like [`sample`], but resolves registered custom-property keyframe values
/// against `resolve_custom` before constructing and interpolating them.
pub fn sample_with_registry(
    frames: &[Frame],
    progress: f64,
    style: &ComputedStyle,
    ctx: UnitContext,
    default_easing: Option<&str>,
    resolve_custom: Option<&dyn Fn(&str, &str, UnitContext) -> Option<(String, CustomInterp)>>,
) -> Vec<(String, Value)> {
    let mut tracks = std::collections::BTreeMap::<&str, Vec<(f64, Value, &str)>>::new();
    let mut custom_interp = std::collections::BTreeMap::<&str, CustomInterp>::new();
    for f in frames {
        let easing = if f.easing == "linear" {
            default_easing.unwrap_or("linear")
        } else {
            &f.easing
        };
        let mut frame_vals = std::collections::BTreeMap::<&str, Value>::new();
        for (name, raw) in &f.values {
            insert_frame_property(
                &mut frame_vals,
                &mut custom_interp,
                name,
                raw,
                style,
                ctx,
                resolve_custom,
            );
        }
        for (k, v) in frame_vals {
            tracks.entry(k).or_default().push((f.offset, v, easing));
        }
    }
    let mut result = Vec::with_capacity(tracks.len());
    for (name, track) in tracks {
        let index = track.partition_point(|(o, _, _)| *o <= progress);
        let overshoot_before_zero =
            index == 0 && track.first().is_some_and(|(o, _, _)| *o == 0.0);
        let needs_start = index == 0 && !overshoot_before_zero;
        let needs_end = (index == track.len() && track[index - 1].0 < 1.0)
            || (overshoot_before_zero && track.len() == 1);
        let base = if needs_start || needs_end {
            match Value::read(name, style) {
                Some(v) => Some(v),
                None => continue,
            }
        } else {
            None
        };
        let (start, a, easing) = if index > 0 {
            track[index - 1].clone()
        } else if overshoot_before_zero {
            track[0].clone()
        } else {
            (0., base.clone().unwrap(), "linear")
        };
        let next_idx = if overshoot_before_zero { 1 } else { index };
        let (end, b, _) = if let Some(next) = track.get(next_idx) {
            next.clone()
        } else if let Some(base) = base {
            (1., base, "linear")
        } else {
            (start, a.clone(), "linear")
        };
        let ratio = if end <= start {
            0.
        } else {
            (progress - start) / (end - start)
        };
        let t = Easing::parse(easing).unwrap_or_default().at(ratio) as f32;
        let value = if name.starts_with("--") {
            match custom_interp.get(name).copied().unwrap_or(CustomInterp::Discrete) {
                CustomInterp::Discrete => {
                    if t < 0.5 { a } else { b }
                }
                CustomInterp::Integer => match (&a, &b) {
                    (Value::Custom(sa), Value::Custom(sb)) => {
                        Value::Custom(interpolate_custom(sa, sb, t, true))
                    }
                    _ => a.interpolate(b, t),
                },
                CustomInterp::Continuous => a.interpolate(b, t),
            }
        } else {
            a.interpolate(b, t)
        };
        result.push((name.to_owned(), value));
    }
    result
}

#[derive(Clone, Debug)]
pub struct Keyframes {
    pub name: String,
    pub media: Option<String>,
    pub frames: std::sync::Arc<[Frame]>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub name: String,
    pub timing: Timing,
    pub paused: bool,
    pub allow_discrete: bool,
}
fn time(s: &str) -> Option<f64> {
    let bytes = s.as_bytes();
    let (body, scale) = if bytes.len() >= 2
        && bytes[bytes.len() - 2].eq_ignore_ascii_case(&b'm')
        && bytes[bytes.len() - 1].eq_ignore_ascii_case(&b's')
    {
        (&s[..bytes.len() - 2], 1.0)
    } else if let Some(&last) = bytes.last()
        && last.eq_ignore_ascii_case(&b's')
    {
        (&s[..bytes.len() - 1], 1000.0)
    } else {
        return None;
    };
    let ms = body.parse::<f64>().ok()? * scale;
    ms.is_finite().then_some(ms)
}
fn format_seconds(ms: f64) -> String {
    let sec = (ms / 1000.0 * 1_000_000.0).round() / 1_000_000.0;
    if sec == 0.0 {
        "0s".into()
    } else {
        format!("{sec}s")
    }
}
fn format_iterations(n: f64) -> String {
    if n.is_infinite() {
        "infinite".into()
    } else {
        let r = (n * 1_000_000.0).round() / 1_000_000.0;
        if r == 0.0 {
            "0".into()
        } else {
            format!("{r}")
        }
    }
}
fn shorthand(item: &str, transition: bool) -> Spec {
    let mut timing = Timing {
        easing: "ease".into(),
        fill: if transition { "backwards" } else { "none" }.into(),
        ..Default::default()
    };
    let mut name = if transition { "all" } else { "none" };
    let mut name_set = false;
    let mut fill_set = false;
    let mut paused = false;
    let mut allow_discrete = false;
    let mut first = true;
    for token in crate::values::split_top_level_spaces(item) {
        let low = token.to_ascii_lowercase();
        if let Some(n) = time(&low) {
            if first {
                timing.duration = n.max(0.);
                first = false;
            } else {
                timing.delay = n;
            }
        } else if Easing::parse(&low).is_some() {
            timing.easing = low;
        } else if !transition && low == "infinite" {
            timing.iterations = f64::INFINITY;
        } else if !transition
            && let Ok(n) = low.parse::<f64>()
            && n >= 0.
        {
            timing.iterations = n;
        } else if !transition
            && matches!(
                low.as_str(),
                "normal" | "reverse" | "alternate" | "alternate-reverse"
            )
        {
            timing.direction = low;
        } else if !transition && matches!(low.as_str(), "forwards" | "backwards" | "both") {
            timing.fill = low;
            fill_set = true;
        } else if !transition && low == "none" && name_set && !fill_set {
            timing.fill = "none".into();
            fill_set = true;
        } else if !transition && matches!(low.as_str(), "running" | "paused") {
            paused = low == "paused";
        } else if transition && low == "allow-discrete" {
            allow_discrete = true;
        } else if transition && low == "normal" {
            allow_discrete = false;
        } else if !matches!(low.as_str(), "allow-discrete" | "initial" | "unset" | "revert") {
            name = token;
            name_set = true;
        }
    }
    Spec {
        name: name.trim_matches(['\'', '"']).into(),
        timing,
        paused,
        allow_discrete,
    }
}

const FIELD_COUNT: usize = 10;
const MAX_INTERNED: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Behavior,
    Delay,
    Direction,
    Duration,
    FillMode,
    IterationCount,
    Name,
    PlayState,
    Property,
    TimingFunction,
}
impl Field {
    const ALL: [Field; FIELD_COUNT] = [
        Field::Behavior,
        Field::Delay,
        Field::Direction,
        Field::Duration,
        Field::FillMode,
        Field::IterationCount,
        Field::Name,
        Field::PlayState,
        Field::Property,
        Field::TimingFunction,
    ];
    fn from_suffix(field: &str) -> Option<Self> {
        Some(match field {
            "-behavior" => Self::Behavior,
            "-delay" => Self::Delay,
            "-direction" => Self::Direction,
            "-duration" => Self::Duration,
            "-fill-mode" => Self::FillMode,
            "-iteration-count" => Self::IterationCount,
            "-name" => Self::Name,
            "-play-state" => Self::PlayState,
            "-property" => Self::Property,
            "-timing-function" => Self::TimingFunction,
            _ => return None,
        })
    }
}

#[derive(Debug)]
struct FieldValue {
    items: Vec<String>,
}
impl FieldValue {
    fn len(&self) -> usize {
        self.items.len()
    }
    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    fn item(&self, index: usize) -> &str {
        &self.items[index % self.items.len()]
    }
}
impl PartialEq for FieldValue {
    fn eq(&self, other: &Self) -> bool {
        self.items == other.items
    }
}

fn split_items(value: &str) -> Vec<String> {
    split_top_level_commas(value)
        .into_iter()
        .take(64)
        .map(|s| s.trim().to_owned())
        .collect()
}

struct FieldCache {
    fields: [std::collections::HashMap<String, Arc<FieldValue>>; FIELD_COUNT],
    bases: [std::collections::HashMap<String, Arc<[Spec]>>; 2],
    declarations: std::collections::HashMap<u64, Vec<Arc<Declarations>>>,
    entries: usize,
}
impl FieldCache {
    fn new() -> Self {
        Self {
            fields: std::array::from_fn(|_| std::collections::HashMap::new()),
            bases: std::array::from_fn(|_| std::collections::HashMap::new()),
            declarations: std::collections::HashMap::new(),
            entries: 0,
        }
    }
    fn clear(&mut self) {
        for map in &mut self.fields {
            map.clear();
        }
        for map in &mut self.bases {
            map.clear();
        }
        self.declarations.clear();
        self.entries = 0;
    }
}
static FIELD_CACHE: std::sync::OnceLock<std::sync::Mutex<FieldCache>> =
    std::sync::OnceLock::new();

fn with_field_cache<T>(f: impl FnOnce(&mut FieldCache) -> T) -> T {
    let mutex = FIELD_CACHE.get_or_init(|| std::sync::Mutex::new(FieldCache::new()));
    let mut cache = mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    f(&mut cache)
}

fn intern_field(field: Field, value: &str) -> Arc<FieldValue> {
    with_field_cache(|cache| {
        if let Some(found) = cache.fields[field as usize].get(value) {
            return Arc::clone(found);
        }
        if cache.entries >= MAX_INTERNED {
            cache.clear();
        }
        let value_arc = Arc::new(FieldValue {
            items: split_items(value),
        });
        cache.fields[field as usize].insert(value.to_owned(), Arc::clone(&value_arc));
        cache.entries += 1;
        value_arc
    })
}

fn intern_base(value: &str, transition: bool) -> Option<Arc<[Spec]>> {
    let slot = usize::from(transition);
    with_field_cache(|cache| {
        if let Some(found) = cache.bases[slot].get(value) {
            return (!found.is_empty()).then(|| Arc::clone(found));
        }
        if cache.entries >= MAX_INTERNED {
            cache.clear();
        }
        let specs: Vec<Spec> = split_top_level_commas(value)
            .into_iter()
            .take(64)
            .map(|v| shorthand(v.trim(), transition))
            .collect();
        let base: Arc<[Spec]> = Arc::from(specs);
        cache.bases[slot].insert(value.to_owned(), Arc::clone(&base));
        cache.entries += 1;
        (!base.is_empty()).then_some(base)
    })
}

fn empty_specs() -> Arc<[Spec]> {
    static EMPTY: std::sync::OnceLock<Arc<[Spec]>> = std::sync::OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from(Vec::<Spec>::new())))
}

fn arc_value_eq<T: PartialEq>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a.as_ref() == b.as_ref(),
        _ => false,
    }
}

fn arc_slice_eq<T: PartialEq>(a: &Option<Arc<[T]>>, b: &Option<Arc<[T]>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a.as_ref() == b.as_ref(),
        _ => false,
    }
}

/// Retain only the winning shorthand and following longhands. Fields are
/// interned in a process-wide cache so a universal rule (e.g. reduced-motion
/// overrides on every element) shares its parsed values across lanes instead
/// of allocating per node.
struct List {
    base: Option<Arc<[Spec]>>,
    fields: [Option<Arc<FieldValue>>; FIELD_COUNT],
    extras: Option<Box<std::collections::BTreeMap<String, Arc<FieldValue>>>>,
    resolved: std::sync::OnceLock<Arc<[Spec]>>,
}
impl Default for List {
    fn default() -> Self {
        Self {
            base: None,
            fields: std::array::from_fn(|_| None),
            extras: None,
            resolved: std::sync::OnceLock::new(),
        }
    }
}
impl Clone for List {
    fn clone(&self) -> Self {
        Self {
            base: self.base.clone(),
            fields: std::array::from_fn(|i| self.fields[i].clone()),
            extras: self.extras.clone(),
            resolved: std::sync::OnceLock::new(),
        }
    }
}
impl std::fmt::Debug for List {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("List")
            .field("base", &self.base)
            .field("fields", &self.fields)
            .field("extras", &self.extras)
            .finish()
    }
}
impl PartialEq for List {
    fn eq(&self, other: &Self) -> bool {
        if !arc_slice_eq(&self.base, &other.base) {
            return false;
        }
        for i in 0..FIELD_COUNT {
            if !arc_value_eq(&self.fields[i], &other.fields[i]) {
                return false;
            }
        }
        match (&self.extras, &other.extras) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                a.len() == b.len()
                    && a.iter().all(|(key, av)| {
                        b.get(key)
                            .is_some_and(|bv| Arc::ptr_eq(av, bv) || av.as_ref() == bv.as_ref())
                    })
            }
            _ => false,
        }
    }
}
impl List {
    fn touch(&mut self) {
        self.resolved = std::sync::OnceLock::new();
    }
    fn field(&self, field: Field) -> Option<&Arc<FieldValue>> {
        self.fields[field as usize].as_ref()
    }
    fn field_by_str(&self, field: &str) -> Option<&Arc<FieldValue>> {
        match Field::from_suffix(field) {
            Some(field) => self.fields[field as usize].as_ref(),
            None => self.extras.as_deref().and_then(|map| map.get(field)),
        }
    }
    fn set_raw_field(&mut self, field: &str, value: Arc<FieldValue>) {
        match Field::from_suffix(field) {
            Some(field) => self.fields[field as usize] = Some(value),
            None => {
                self.extras
                    .get_or_insert_with(|| Box::new(std::collections::BTreeMap::new()))
                    .insert(field.to_owned(), value);
            }
        }
        self.touch();
    }
    fn remove_field(&mut self, field: &str) {
        match Field::from_suffix(field) {
            Some(field) => self.fields[field as usize] = None,
            None => {
                if let Some(map) = self.extras.as_deref_mut() {
                    map.remove(field);
                    if map.is_empty() {
                        self.extras = None;
                    }
                }
            }
        }
        self.touch();
    }
    fn set(&mut self, field: &str, value: &str, transition: bool) {
        if field.is_empty() {
            self.base = intern_base(value, transition);
            self.fields = std::array::from_fn(|_| None);
            self.extras = None;
        } else if let Some(field) = Field::from_suffix(field) {
            self.fields[field as usize] = Some(intern_field(field, value));
        } else {
            let raw = Arc::new(FieldValue {
                items: split_items(value),
            });
            self.extras
                .get_or_insert_with(|| Box::new(std::collections::BTreeMap::new()))
                .insert(field.to_owned(), raw);
        }
        self.touch();
    }
    fn base_len(&self) -> usize {
        self.base.as_deref().map_or(0, <[Spec]>::len)
    }
    fn item_count(&self, transition: bool) -> usize {
        let key = if transition {
            Field::Property
        } else {
            Field::Name
        };
        match self.field(key) {
            Some(items) => items.len(),
            None => self.base_len().max(1),
        }
    }
    fn base_spec(&self, index: usize) -> Option<&Spec> {
        let base = self.base.as_deref()?;
        (!base.is_empty()).then(|| &base[index % base.len()])
    }
    /// True if any resolved animation entry has a non-`none` name. This scans
    /// raw interned fields without building `Vec<Spec>` or allocating strings.
    fn has_active_animation(&self) -> bool {
        let count = self.item_count(false);
        for i in 0..count {
            let mut name: &str = self.base_spec(i).map_or("none", |spec| spec.name.as_str());
            for field in [Field::Name, Field::Property] {
                if let Some(items) = self.field(field)
                    && !items.is_empty()
                {
                    name = items.item(i).trim_matches(['\'', '"']);
                }
            }
            if name != "none" {
                return true;
            }
        }
        false
    }
    /// True if any transition entry can start a transition: its resolved
    /// property is not `none` and duration + delay is positive.
    fn has_active_transition(&self) -> bool {
        let count = self.item_count(true);
        for i in 0..count {
            let base = self.base_spec(i);
            let mut name: &str = base.map_or("all", |spec| spec.name.as_str());
            let mut duration = base.map_or(0.0, |spec| spec.timing.duration);
            let mut delay = base.map_or(0.0, |spec| spec.timing.delay);
            if let Some(items) = self.field(Field::Delay)
                && !items.is_empty()
            {
                delay = time(items.item(i)).unwrap_or(0.);
            }
            if let Some(items) = self.field(Field::Duration)
                && !items.is_empty()
            {
                duration = time(items.item(i)).unwrap_or(0.).max(0.);
            }
            for field in [Field::Name, Field::Property] {
                if let Some(items) = self.field(field)
                    && !items.is_empty()
                {
                    name = items.item(i).trim_matches(['\'', '"']);
                }
            }
            let mut normalized = name;
            if normalized.len() >= 8
                && normalized.as_bytes()[..8].eq_ignore_ascii_case(b"-webkit-")
            {
                normalized = &normalized[8..];
            }
            if !normalized.eq_ignore_ascii_case("none") && duration + delay > 0.0 {
                return true;
            }
        }
        false
    }
    fn build_items(&self, transition: bool) -> Vec<Spec> {
        let count = self.item_count(transition);
        let mut out = Vec::new();
        for i in 0..count {
            let mut spec = self
                .base_spec(i)
                .cloned()
                .unwrap_or_else(|| shorthand("", transition));
            for field in Field::ALL {
                let Some(items) = self.field(field) else {
                    continue;
                };
                if items.is_empty() {
                    continue;
                }
                let value = items.item(i);
                match field {
                    Field::Name | Field::Property => {
                        spec.name = value.trim_matches(['\'', '"']).to_string()
                    }
                    Field::Duration => {
                        spec.timing.duration = time(value).unwrap_or(0.).max(0.)
                    }
                    Field::Delay => spec.timing.delay = time(value).unwrap_or(0.),
                    Field::IterationCount => {
                        spec.timing.iterations = if value.eq_ignore_ascii_case("infinite") {
                            f64::INFINITY
                        } else {
                            value.parse::<f64>().unwrap_or(1.).max(0.)
                        }
                    }
                    Field::PlayState => spec.paused = value.eq_ignore_ascii_case("paused"),
                    Field::Behavior => {
                        if value.eq_ignore_ascii_case("allow-discrete") {
                            spec.allow_discrete = true;
                        } else if value.eq_ignore_ascii_case("normal") {
                            spec.allow_discrete = false;
                        }
                    }
                    Field::FillMode => {
                        if value.eq_ignore_ascii_case("none") {
                            spec.timing.fill = "none".into();
                        } else if value.eq_ignore_ascii_case("forwards") {
                            spec.timing.fill = "forwards".into();
                        } else if value.eq_ignore_ascii_case("backwards") {
                            spec.timing.fill = "backwards".into();
                        } else if value.eq_ignore_ascii_case("both") {
                            spec.timing.fill = "both".into();
                        }
                    }
                    Field::Direction => {
                        if value.eq_ignore_ascii_case("normal") {
                            spec.timing.direction = "normal".into();
                        } else if value.eq_ignore_ascii_case("reverse") {
                            spec.timing.direction = "reverse".into();
                        } else if value.eq_ignore_ascii_case("alternate") {
                            spec.timing.direction = "alternate".into();
                        } else if value.eq_ignore_ascii_case("alternate-reverse") {
                            spec.timing.direction = "alternate-reverse".into();
                        }
                    }
                    Field::TimingFunction => {
                        if Easing::parse(value).is_some() {
                            spec.timing.easing = value.to_ascii_lowercase();
                        }
                    }
                }
            }
            out.push(spec);
        }
        out
    }
    fn items(&self, transition: bool) -> Arc<[Spec]> {
        let has_fields = self.fields.iter().any(Option::is_some)
            || self.extras.as_ref().is_some_and(|map| !map.is_empty());
        if !has_fields {
            return self.base.clone().unwrap_or_else(empty_specs);
        }
        Arc::clone(
            self.resolved
                .get_or_init(|| Arc::from(self.build_items(transition))),
        )
    }
    fn resolved_field_values(&self, field: &str) -> Option<Vec<String>> {
        if let Some(raw_items) = self.field_by_str(field)
            && !raw_items.is_empty()
        {
            return Some(raw_items.items.clone());
        }
        if let Some(base) = self.base.as_deref().filter(|base| !base.is_empty()) {
            let values: Vec<String> = base
                .iter()
                .map(|spec| match field {
                    "-name" => spec.name.clone(),
                    "-property" => spec.name.to_ascii_lowercase(),
                    "-duration" => format_seconds(spec.timing.duration),
                    "-delay" => format_seconds(spec.timing.delay),
                    "-timing-function" => spec.timing.easing.to_ascii_lowercase(),
                    "-iteration-count" => format_iterations(spec.timing.iterations),
                    "-direction" => spec.timing.direction.clone(),
                    "-fill-mode" => spec.timing.fill.clone(),
                    "-play-state" => if spec.paused { "paused" } else { "running" }.into(),
                    "-timeline" => "auto".into(),
                    "-range-start" | "-range-end" => "normal".into(),
                    "-behavior" => if spec.allow_discrete { "allow-discrete" } else { "normal" }.into(),
                    _ => String::new(),
                })
                .collect();
            return Some(values);
        }
        None
    }
    fn serialize_field(&self, field: &str, transition: bool) -> Option<String> {
        if let Some(raw_items) = self.field_by_str(field)
            && !raw_items.is_empty()
        {
            let formatted: Vec<String> = raw_items
                .items
                .iter()
                .map(|v| match field {
                    "-name" => {
                        let s = v.trim().trim_matches(['\'', '"']);
                        if s.is_empty() { "none".into() } else { s.to_owned() }
                    }
                    "-property" => {
                        let s = v.trim().trim_matches(['\'', '"']).to_ascii_lowercase();
                        if s.is_empty() { "all".into() } else { s }
                    }
                    "-duration" => format_seconds(time(v).unwrap_or(0.).max(0.)),
                    "-delay" => format_seconds(time(v).unwrap_or(0.)),
                    "-timing-function" => {
                        if Easing::parse(v).is_some() {
                            v.trim().to_ascii_lowercase()
                        } else {
                            "ease".into()
                        }
                    }
                    "-iteration-count" => {
                        if v.eq_ignore_ascii_case("infinite") {
                            "infinite".into()
                        } else {
                            format_iterations(v.parse::<f64>().unwrap_or(1.).max(0.))
                        }
                    }
                    "-direction" => {
                        let low = v.to_ascii_lowercase();
                        if matches!(
                            low.as_str(),
                            "normal" | "reverse" | "alternate" | "alternate-reverse"
                        ) {
                            low
                        } else {
                            "normal".into()
                        }
                    }
                    "-fill-mode" => {
                        let low = v.to_ascii_lowercase();
                        if matches!(low.as_str(), "none" | "forwards" | "backwards" | "both") {
                            low
                        } else {
                            "none".into()
                        }
                    }
                    "-play-state" => {
                        if v.eq_ignore_ascii_case("paused") {
                            "paused".into()
                        } else {
                            "running".into()
                        }
                    }
                    "-behavior" => {
                        if v.eq_ignore_ascii_case("allow-discrete") {
                            "allow-discrete".into()
                        } else {
                            "normal".into()
                        }
                    }
                    _ => v.clone(),
                })
                .collect();
            return Some(formatted.join(", "));
        }
        if let Some(base) = self.base.as_deref().filter(|base| !base.is_empty()) {
            let formatted: Vec<String> = base
                .iter()
                .map(|spec| match field {
                    "-name" => spec.name.clone(),
                    "-property" => spec.name.to_ascii_lowercase(),
                    "-duration" => format_seconds(spec.timing.duration),
                    "-delay" => format_seconds(spec.timing.delay),
                    "-timing-function" => spec.timing.easing.to_ascii_lowercase(),
                    "-iteration-count" => format_iterations(spec.timing.iterations),
                    "-direction" => spec.timing.direction.clone(),
                    "-fill-mode" => spec.timing.fill.clone(),
                    "-play-state" => if spec.paused { "paused" } else { "running" }.into(),
                    "-timeline" => "auto".into(),
                    "-range-start" | "-range-end" => "normal".into(),
                    "-behavior" => if spec.allow_discrete { "allow-discrete" } else { "normal" }.into(),
                    _ => String::new(),
                })
                .collect();
            return Some(formatted.join(", "));
        }
        let _ = transition;
        None
    }
    fn serialize_shorthand(&self, transition: bool) -> String {
        let specs = self.items(transition);
        if specs.is_empty() {
            return if transition {
                "all 0s ease 0s".into()
            } else {
                "0s ease 0s 1 normal none running none".into()
            };
        }
        specs
            .iter()
            .map(|s| {
                if transition {
                    format!(
                        "{} {} {} {}",
                        s.name.to_ascii_lowercase(),
                        format_seconds(s.timing.duration),
                        s.timing.easing.to_ascii_lowercase(),
                        format_seconds(s.timing.delay)
                    )
                } else {
                    format!(
                        "{} {} {} {} {} {} {} {}",
                        format_seconds(s.timing.duration),
                        s.timing.easing.to_ascii_lowercase(),
                        format_seconds(s.timing.delay),
                        format_iterations(s.timing.iterations),
                        s.timing.direction,
                        s.timing.fill,
                        if s.paused { "paused" } else { "running" },
                        s.name
                    )
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Retain only the winning shorthand and following longhands. Lists of
/// duration, delay and easing repeat to match the list of names.
#[derive(Clone, Debug, Default)]
pub struct Declarations {
    animations: List,
    transitions: List,
}
impl PartialEq for Declarations {
    fn eq(&self, other: &Self) -> bool {
        self.animations == other.animations && self.transitions == other.transitions
    }
}
impl Declarations {
    fn content_hash(&self) -> u64 {
        fn mix(hash: &mut u64, word: u64) {
            *hash ^= word;
            *hash = hash.wrapping_mul(0x100000001b3);
        }
        let mut hash = 0xcbf29ce484222325u64;
        for list in [&self.animations, &self.transitions] {
            match &list.base {
                Some(base) => mix(&mut hash, Arc::as_ptr(base) as *const u8 as usize as u64),
                None => mix(&mut hash, 0),
            }
            for slot in &list.fields {
                match slot {
                    Some(value) => {
                        mix(&mut hash, Arc::as_ptr(value) as *const u8 as usize as u64)
                    }
                    None => mix(&mut hash, 0),
                }
            }
        }
        hash
    }
    pub(crate) fn set(&mut self, key: &str, value: &str) {
        let key = key.strip_prefix("-webkit-").unwrap_or(key);
        if let Some(field) = key.strip_prefix("animation") {
            self.animations.set(field, value, false);
        } else if let Some(field) = key.strip_prefix("transition") {
            self.transitions.set(field, value, true);
        }
    }
    pub(crate) fn reset_property(&mut self, key: &str, from: Option<&Declarations>) {
        let key = key.strip_prefix("-webkit-").unwrap_or(key);
        let copy = |dst: &mut List, src: Option<&List>, field: &str| {
            if field.is_empty() {
                if let Some(s) = src {
                    *dst = s.clone();
                } else {
                    *dst = List::default();
                }
            } else if let Some(vals) = src.and_then(|s| s.resolved_field_values(field)) {
                dst.set_raw_field(field, Arc::new(FieldValue { items: vals }));
            } else {
                dst.remove_field(field);
                if dst.base_len() > 0 {
                    let default_val = match field {
                        "-name" => "none",
                        "-property" => "all",
                        "-duration" | "-delay" => "0s",
                        "-timing-function" => "ease",
                        "-iteration-count" => "1",
                        "-direction" => "normal",
                        "-fill-mode" => "none",
                        "-play-state" => "running",
                        "-behavior" => "normal",
                        _ => "",
                    };
                    if !default_val.is_empty() {
                        let value = Arc::new(FieldValue {
                            items: vec![default_val.into()],
                        });
                        dst.set_raw_field(field, value);
                    }
                }
            }
        };
        if let Some(field) = key.strip_prefix("animation") {
            copy(&mut self.animations, from.map(|d| &d.animations), field);
        } else if let Some(field) = key.strip_prefix("transition") {
            copy(&mut self.transitions, from.map(|d| &d.transitions), field);
        }
    }
    pub fn animations(&self) -> Arc<[Spec]> {
        self.animations.items(false)
    }
    pub fn transitions(&self) -> Arc<[Spec]> {
        self.transitions.items(true)
    }
    /// True if any animation entry has a real animation name (`!= none`).
    /// Allocates nothing and does not build `Vec<Spec>`.
    pub fn has_active_animation(&self) -> bool {
        self.animations.has_active_animation()
    }
    /// True if any transition entry can actually run (property != none and
    /// duration + delay > 0). Allocates nothing.
    pub fn has_active_transition(&self) -> bool {
        self.transitions.has_active_transition()
    }
    pub fn has_active_motion(&self) -> bool {
        self.has_active_animation() || self.has_active_transition()
    }
    pub fn is_inert(&self) -> bool {
        !self.has_active_motion()
    }
    pub fn computed_property(motion: Option<&Self>, key: &str) -> Option<String> {
        let key = key
            .strip_prefix("-webkit-")
            .or_else(|| key.strip_prefix("webkit-"))
            .unwrap_or(key);
        let (is_transition, field, initial) = match key {
            "animation" => {
                return Some(
                    motion
                        .map(|m| m.animations.serialize_shorthand(false))
                        .unwrap_or_else(|| "0s ease 0s 1 normal none running none".into()),
                );
            }
            "transition" => {
                return Some(
                    motion
                        .map(|m| m.transitions.serialize_shorthand(true))
                        .unwrap_or_else(|| "all 0s ease 0s".into()),
                );
            }
            "animation-name" => (false, "-name", "none"),
            "animation-duration" => (false, "-duration", "0s"),
            "animation-timing-function" => (false, "-timing-function", "ease"),
            "animation-delay" => (false, "-delay", "0s"),
            "animation-iteration-count" => (false, "-iteration-count", "1"),
            "animation-direction" => (false, "-direction", "normal"),
            "animation-fill-mode" => (false, "-fill-mode", "none"),
            "animation-play-state" => (false, "-play-state", "running"),
            "animation-timeline" => (false, "-timeline", "auto"),
            "animation-range-start" | "animation-range-end" => {
                let is_start = key == "animation-range-start";
                let Some(m) = motion else {
                    return Some("normal".into());
                };
                let field = if is_start {
                    "-range-start"
                } else {
                    "-range-end"
                };
                if let Some(items) = extra_field_items(&m.animations, field) {
                    return Some(items.join(", "));
                }
                if let Some(items) = extra_field_items(&m.animations, "-range") {
                    let ctx = crate::UnitContext::default();
                    let mut out = Vec::with_capacity(items.len());
                    for item in items {
                        let (start, end) =
                            crate::timeline::parse_range_pair(item, ctx).unwrap_or((
                                crate::timeline::RangeBoundary::Normal,
                                None,
                            ));
                        let boundary = if is_start {
                            start
                        } else {
                            end.unwrap_or_else(|| default_range_end(&start))
                        };
                        out.push(boundary.css_text(is_start));
                    }
                    return Some(out.join(", "));
                }
                return Some("normal".into());
            }
            "animation-range" => {
                let Some(m) = motion else {
                    return Some("normal".into());
                };
                if let Some(items) = extra_field_items(&m.animations, "-range") {
                    return Some(items.join(", "));
                }
                let starts = extra_field_items(&m.animations, "-range-start");
                let ends = extra_field_items(&m.animations, "-range-end");
                if starts.is_none() && ends.is_none() {
                    return Some("normal".into());
                }
                let specs = m.animations();
                let count = specs.len().max(1);
                let mut out = Vec::with_capacity(count);
                for i in 0..count {
                    let start = starts.map_or("normal", |v| v[i % v.len()].as_str());
                    let end = ends.map_or("normal", |v| v[i % v.len()].as_str());
                    if start == "normal" && end == "normal" {
                        out.push("normal".to_owned());
                    } else {
                        out.push(format!("{start} {end}"));
                    }
                }
                return Some(out.join(", "));
            }
            "transition-property" => (true, "-property", "all"),
            "transition-duration" => (true, "-duration", "0s"),
            "transition-timing-function" => (true, "-timing-function", "ease"),
            "transition-delay" => (true, "-delay", "0s"),
            "transition-behavior" => (true, "-behavior", "normal"),
            _ => return None,
        };
        let list = motion.map(|m| {
            if is_transition {
                &m.transitions
            } else {
                &m.animations
            }
        });
        Some(
            list.and_then(|l| l.serialize_field(field, is_transition))
                .unwrap_or_else(|| initial.into()),
        )
    }

    /// Resolves per-animation scroll timeline references and ranges. Entries
    /// with `animation-timeline: auto` return `None` and stay on the document
    /// timeline.
    pub fn animation_timeline_specs(
        &self,
        ctx: UnitContext,
    ) -> Vec<Option<crate::timeline::ScrollTimelineSpec>> {
        let specs = self.animations();
        if specs.is_empty() {
            return Vec::new();
        }
        let timelines = extra_field_items(&self.animations, "-timeline");
        let range_shorthand = extra_field_items(&self.animations, "-range");
        let starts = extra_field_items(&self.animations, "-range-start");
        let ends = extra_field_items(&self.animations, "-range-end");
        let mut out = Vec::with_capacity(specs.len());
        for i in 0..specs.len() {
            let raw = timelines.map_or("auto", |v| v[i % v.len()].trim());
            let reference = crate::timeline::parse_timeline_reference(raw, ctx)
                .unwrap_or(crate::timeline::TimelineReference::Auto);
            if matches!(&reference, crate::timeline::TimelineReference::Auto) {
                out.push(None);
                continue;
            }
            let (mut range_start, mut range_end) = match range_shorthand {
                Some(items) => crate::timeline::parse_range_pair(
                    items[i % items.len()].as_str(),
                    ctx,
                )
                .map(|(start, end)| {
                    let resolved_end = end.unwrap_or_else(|| default_range_end(&start));
                    (start, resolved_end)
                })
                .unwrap_or((
                    crate::timeline::RangeBoundary::Normal,
                    crate::timeline::RangeBoundary::Normal,
                )),
                None => (
                    crate::timeline::RangeBoundary::Normal,
                    crate::timeline::RangeBoundary::Normal,
                ),
            };
            if let Some(items) = starts {
                range_start = crate::timeline::parse_range_boundary_value(
                    items[i % items.len()].trim(),
                    true,
                    ctx,
                )
                .unwrap_or_default();
            }
            if let Some(items) = ends {
                range_end = crate::timeline::parse_range_boundary_value(
                    items[i % items.len()].trim(),
                    false,
                    ctx,
                )
                .unwrap_or_default();
            }
            out.push(Some(crate::timeline::ScrollTimelineSpec {
                reference,
                range_start,
                range_end,
            }));
        }
        out
    }
}

fn default_range_end(start: &crate::timeline::RangeBoundary) -> crate::timeline::RangeBoundary {
    match start {
        crate::timeline::RangeBoundary::Named { name, .. } => {
            crate::timeline::RangeBoundary::Named {
                name: *name,
                offset: None,
            }
        }
        _ => crate::timeline::RangeBoundary::Normal,
    }
}

fn extra_field_items<'a>(list: &'a List, field: &str) -> Option<&'a [String]> {
    list.field_by_str(field).map(|value| value.items.as_slice())
}

/// Share identical motion declaration sets (a universal reduced-motion rule
/// produces one Arc for all elements) and drop duplicate scratch allocations.
pub(crate) fn intern_motion(motion: Option<Arc<Declarations>>) -> Option<Arc<Declarations>> {
    let motion = motion?;
    if motion.animations.extras.is_some() || motion.transitions.extras.is_some() {
        return Some(motion);
    }
    let hash = motion.content_hash();
    with_field_cache(|cache| {
        if let Some(bucket) = cache.declarations.get(&hash)
            && let Some(existing) = bucket.iter().find(|entry| entry.as_ref() == motion.as_ref())
        {
            return Some(Arc::clone(existing));
        }
        if cache.entries >= MAX_INTERNED {
            cache.clear();
        }
        cache.entries += 1;
        cache
            .declarations
            .entry(hash)
            .or_default()
            .push(Arc::clone(&motion));
        Some(motion)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn universal_reduced_motion_overrides_are_inert_with_preserved_computed_values() {
        let mut spec = Declarations::default();
        spec.set("animation-delay", "-0.01ms");
        spec.set("animation-duration", "0.01ms");
        spec.set("animation-iteration-count", "1");
        spec.set("transition-duration", "0ms");
        assert!(!spec.has_active_animation());
        assert!(!spec.has_active_transition());
        assert!(spec.is_inert());
        assert_eq!(
            Declarations::computed_property(Some(&spec), "animation-duration").as_deref(),
            Some("0.00001s")
        );
        assert_eq!(
            Declarations::computed_property(Some(&spec), "animation-delay").as_deref(),
            Some("-0.00001s")
        );
        assert_eq!(
            Declarations::computed_property(Some(&spec), "animation-iteration-count").as_deref(),
            Some("1")
        );
        assert_eq!(
            Declarations::computed_property(Some(&spec), "animation-name").as_deref(),
            Some("none")
        );
        assert_eq!(
            Declarations::computed_property(Some(&spec), "transition-duration").as_deref(),
            Some("0s")
        );
        assert_eq!(
            Declarations::computed_property(Some(&spec), "transition-property").as_deref(),
            Some("all")
        );
        assert_eq!(
            Declarations::computed_property(Some(&spec), "animation").as_deref(),
            Some("0.00001s ease -0.00001s 1 normal none running none")
        );
        let tracks = spec.animations();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].name, "none");
        assert_eq!(tracks[0].timing.duration, 0.01);
        assert_eq!(tracks[0].timing.delay, -0.01);
        let transitions = spec.transitions();
        assert_eq!(transitions.len(), 1);
        assert_eq!(transitions[0].name, "all");
        assert_eq!(transitions[0].timing.duration, 0.0);
    }

    #[test]
    fn active_motion_checks_distinguish_real_animations_and_transitions() {
        let mut animation = Declarations::default();
        animation.set("animation-duration", "0.01ms");
        animation.set("animation-name", "pulse");
        assert!(animation.has_active_animation());
        assert!(!animation.has_active_transition());
        assert!(!animation.is_inert());
        assert_eq!(animation.animations()[0].timing.duration, 0.01);
        animation.set("animation-name", "none");
        assert!(animation.is_inert());

        let mut transition = Declarations::default();
        transition.set("transition", "color 1s");
        assert!(transition.has_active_transition());
        assert!(!transition.has_active_animation());
        transition.set("transition-property", "none");
        assert!(transition.is_inert());
        transition.set("transition-property", "color");
        transition.set("transition-duration", "0ms");
        assert!(transition.is_inert());
        transition.set("transition-delay", "1ms");
        assert!(transition.has_active_transition());
        let mut delayed_webkitted = Declarations::default();
        delayed_webkitted.set("transition-property", "-webkit-color");
        delayed_webkitted.set("transition-duration", "10ms");
        assert!(delayed_webkitted.has_active_transition());
        let mut zero_shorthand = Declarations::default();
        zero_shorthand.set("transition", "all 0s");
        assert!(zero_shorthand.is_inert());
    }

    #[test]
    fn css_track_lists_repeat_and_resolve_subranges() {
        let mut spec = Declarations::default();
        spec.set(
            "animation",
            "slide 1s ease 2 alternate both, fade 120ms steps(4, end) -60ms paused",
        );
        spec.set("animation-duration", "200ms");
        let tracks = spec.animations();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].name, "slide");
        assert_eq!(tracks[0].timing.sample(400.), Some((0., 1.)));
        assert!(tracks[1].paused);
        assert_eq!(tracks[1].timing.sample(0.), Some((0.25, 0.)));
        spec.set("transition", "opacity .25s ease-out, transform 1s 15ms");
        assert_eq!(spec.transitions()[0].timing.duration, 250.);
        assert_eq!(spec.transitions()[1].timing.delay, 15.);
        assert_eq!(
            Declarations::computed_property(Some(&spec), "animation-name").as_deref(),
            Some("slide, fade")
        );
        assert_eq!(
            Declarations::computed_property(Some(&spec), "animation-duration").as_deref(),
            Some("0.2s")
        );
        assert_eq!(
            Declarations::computed_property(Some(&spec), "transition-duration").as_deref(),
            Some("0.25s, 1s")
        );
        assert_eq!(
            Declarations::computed_property(Some(&spec), "transition-delay").as_deref(),
            Some("0s, 0.015s")
        );
        assert_eq!(
            Declarations::computed_property(None, "animation-name").as_deref(),
            Some("none")
        );
        assert_eq!(
            Declarations::computed_property(None, "transition-property").as_deref(),
            Some("all")
        );
    }

    #[test]
    fn extended_motion_values_parse_interpolate_and_apply() {
        let mut st = ComputedStyle::default();
        let ctx = UnitContext::default();

        // background-position
        let bg_a = Value::parse("background-position", "0% 50%", &st, ctx).unwrap();
        let bg_b = Value::parse("background-position", "100% 50%", &st, ctx).unwrap();
        bg_a.interpolate(bg_b, 0.5).apply("background-position", &mut st);
        assert_eq!(st.background_pos_x, BgPos::Ratio(0.5));
        assert_eq!(st.background_pos_y, BgPos::Ratio(0.5));

        // border-bottom-color & border-radius
        let bc_a = Value::parse("border-bottom-color", "rgb(0, 0, 0)", &st, ctx).unwrap();
        let bc_b = Value::parse("border-bottom-color", "rgb(200, 100, 50)", &st, ctx).unwrap();
        bc_a.interpolate(bc_b, 0.5).apply("border-bottom-color", &mut st);
        assert_eq!(st.border_bottom_color, CssColor::rgb(100, 50, 25));

        let br_a = Value::parse("border-radius", "4px 8px", &st, ctx).unwrap();
        let br_b = Value::parse("border-radius", "24px 16px", &st, ctx).unwrap();
        br_a.interpolate(br_b, 0.5).apply("border-radius", &mut st);
        assert_eq!(st.border_radius, [14.0, 12.0, 14.0, 12.0]);

        // box-shadow (including none -> shadow padding)
        let sh_a = Value::parse("box-shadow", "none", &st, ctx).unwrap();
        let sh_b = Value::parse("box-shadow", "0px 10px 20px 4px rgba(0, 100, 200, 1)", &st, ctx).unwrap();
        sh_a.interpolate(sh_b, 0.5).apply("box-shadow", &mut st);
        assert_eq!(st.box_shadows.len(), 1);
        assert_eq!(st.box_shadows[0].offset_y, 5.0);
        assert_eq!(st.box_shadows[0].blur, 10.0);
        assert_eq!(st.box_shadows[0].spread, 2.0);

        // filter (hue-rotate angle interpolation & none -> blur+brightness)
        let f_a = Value::parse("filter", "none", &st, ctx).unwrap();
        let f_b = Value::parse("filter", "blur(10px) brightness(1.5) hue-rotate(180deg)", &st, ctx).unwrap();
        f_a.interpolate(f_b, 0.5).apply("filter", &mut st);
        assert_eq!(
            crate::effects::css_text(st.filters.as_ref()),
            "blur(5px) brightness(1.25) hue-rotate(90deg)"
        );

        // clip-path (inset, circle, polygon)
        let cp_a = Value::parse("clip-path", "inset(0% 100% 0% 0%)", &st, ctx).unwrap();
        let cp_b = Value::parse("clip-path", "inset(0% 0% 0% 0%)", &st, ctx).unwrap();
        cp_a.interpolate(cp_b, 0.5).apply("clip-path", &mut st);
        assert_eq!(
            st.clip_path.as_deref().map(ClipPath::css_text).as_deref(),
            Some("inset(0px 50% 0px 0px)")
        );

        // SVG stroke-dashoffset, fill, stroke
        let dash_a = Value::parse("stroke-dashoffset", "200", &st, ctx).unwrap();
        let dash_b = Value::parse("stroke-dashoffset", "0", &st, ctx).unwrap();
        dash_a.interpolate(dash_b, 0.25).apply("stroke-dashoffset", &mut st);
        assert_eq!(st.vector_style().stroke_dashoffset, Some(LengthVal::Px(150.0)));

        let fill_a = Value::parse("fill", "#000000", &st, ctx).unwrap();
        let fill_b = Value::parse("fill", "#00ff00", &st, ctx).unwrap();
        fill_a.interpolate(fill_b, 0.5).apply("fill", &mut st);
        assert_eq!(st.fill, SvgPaint::Color(CssColor::rgb(0, 128, 0)));
    }

    #[test]
    fn multilayer_background_position_axis_preserves_per_layer_positions() {
        let mut st = ComputedStyle::default();
        st.background_layers = vec![
            crate::BackgroundLayer {
                pos_x: BgPos::Ratio(0.0),
                pos_y: BgPos::Ratio(0.0),
                ..Default::default()
            },
            crate::BackgroundLayer {
                pos_x: BgPos::Ratio(1.0),
                pos_y: BgPos::Ratio(0.0),
                ..Default::default()
            },
        ];
        let mut end = st.clone();
        end.background_layers[0].pos_x = BgPos::Ratio(0.5);
        end.background_layers[1].pos_x = BgPos::Ratio(1.0);

        let from = Value::read("background-position-x", &st).unwrap();
        let to = Value::read("background-position-x", &end).unwrap();
        assert_ne!(from, to);
        from.interpolate(to, 0.5)
            .apply("background-position-x", &mut st);
        assert_eq!(st.background_layers[0].pos_x, BgPos::Ratio(0.25));
        assert_eq!(st.background_layers[1].pos_x, BgPos::Ratio(1.0));
    }

    #[test]
    fn keyframe_shorthand_overridden_by_longhand_resolves_once_per_frame() {
        let st = ComputedStyle::default();
        let ctx = UnitContext::default();
        let frames = vec![
            Frame {
                offset: 0.0,
                easing: "linear".into(),
                values: vec![("margin-left".into(), "0px".into())],
            },
            Frame {
                offset: 1.0,
                easing: "linear".into(),
                values: vec![
                    ("margin".into(), "100px".into()),
                    ("margin-left".into(), "200px".into()),
                ],
            },
        ];
        let sampled = sample(&frames, 0.5, &st, ctx, Some("linear"));
        let ml = sampled
            .iter()
            .find(|(k, _)| k == "margin-left")
            .map(|(_, v)| v.clone());
        assert_eq!(ml, Some(Value::Length(LengthVal::Px(100.0))));
    }

    #[test]
    fn percentage_border_radius_interpolates_without_sentinel_spike() {
        let mut st = ComputedStyle::default();
        let ctx = UnitContext::default();

        // Shorthand border-radius: 0% -> 50% at t=0.5 must be 25%, not 4999.5px.
        let a = Value::parse("border-radius", "0%", &st, ctx).unwrap();
        let b = Value::parse("border-radius", "50%", &st, ctx).unwrap();
        a.interpolate(b, 0.5).apply("border-radius", &mut st);
        assert_eq!(st.border_radius_len, [
            LengthVal::Percent(25.0),
            LengthVal::Percent(25.0),
            LengthVal::Percent(25.0),
            LengthVal::Percent(25.0),
        ]);
        assert_eq!(st.resolved_border_radius(100.0, 100.0), [25.0; 4]);

        // Corner longhand: 0% -> 50% at t=0.5 must be 25%.
        let ca = Value::parse("border-top-left-radius", "0%", &st, ctx).unwrap();
        let cb = Value::parse("border-top-left-radius", "50%", &st, ctx).unwrap();
        ca.interpolate(cb, 0.5)
            .apply("border-top-left-radius", &mut st);
        assert_eq!(st.border_radius_len[0], LengthVal::Percent(25.0));

        // Mixed length + percentage: 10px -> 50% at t=0.5 -> calc(25% + 5px) -> 30px on 100x100.
        let ma = Value::parse("border-top-right-radius", "10px", &st, ctx).unwrap();
        let mb = Value::parse("border-top-right-radius", "50%", &st, ctx).unwrap();
        ma.interpolate(mb, 0.5)
            .apply("border-top-right-radius", &mut st);
        assert_eq!(
            st.border_radius_len[1],
            LengthVal::Calc {
                px: 5.0,
                percent: 25.0
            }
        );
        assert_eq!(st.resolved_border_radius(100.0, 100.0)[1], 30.0);
    }

    #[test]
    fn repeatable_background_position_lists_expand_to_lcm() {
        let mut st = ComputedStyle::default();
        st.background_layers = vec![crate::BackgroundLayer::default(); 6];
        let ctx = UnitContext::default();

        // 2-entry vs 3-entry background-position-x -> LCM = 6 entries.
        let ax = Value::parse("background-position-x", "0%, 100%", &st, ctx).unwrap();
        let bx = Value::parse("background-position-x", "0%, 50%, 100%", &st, ctx).unwrap();
        ax.interpolate(bx, 0.5)
            .apply("background-position-x", &mut st);
        let xs: Vec<BgPos> = st.background_layers.iter().map(|l| l.pos_x).collect();
        assert_eq!(
            xs,
            vec![
                BgPos::Px(0.0),
                BgPos::Ratio(0.75),
                BgPos::Ratio(0.5),
                BgPos::Ratio(0.5),
                BgPos::Ratio(0.25),
                BgPos::Ratio(1.0),
            ]
        );

        // 2-entry vs 3-entry background-position shorthand -> LCM = 6 pairs.
        let ap = Value::parse("background-position", "0% 0%, 100% 100%", &st, ctx).unwrap();
        let bp =
            Value::parse("background-position", "0% 0%, 50% 50%, 100% 100%", &st, ctx).unwrap();
        ap.interpolate(bp, 0.5)
            .apply("background-position", &mut st);
        let ys: Vec<BgPos> = st.background_layers.iter().map(|l| l.pos_y).collect();
        assert_eq!(
            ys,
            vec![
                BgPos::Px(0.0),
                BgPos::Ratio(0.75),
                BgPos::Ratio(0.5),
                BgPos::Ratio(0.5),
                BgPos::Ratio(0.25),
                BgPos::Ratio(1.0),
            ]
        );
    }

    #[test]
    fn inherited_motion_longhands_copy_from_parent_shorthand() {
        let mut parent = Declarations::default();
        parent.set("animation", "pulse 2s ease-in 100ms infinite alternate both paused");
        parent.set("transition", "opacity 400ms linear 50ms, transform 600ms ease-out");

        let mut child = Declarations::default();
        child.set("animation", "spin 1s linear");
        child.reset_property("animation-duration", Some(&parent));
        child.reset_property("animation-timing-function", Some(&parent));
        child.reset_property("animation-delay", Some(&parent));
        assert_eq!(
            Declarations::computed_property(Some(&child), "animation-duration").as_deref(),
            Some("2s")
        );
        assert_eq!(
            Declarations::computed_property(Some(&child), "animation-timing-function").as_deref(),
            Some("ease-in")
        );
        assert_eq!(
            Declarations::computed_property(Some(&child), "animation-delay").as_deref(),
            Some("0.1s")
        );
        assert_eq!(child.animations()[0].timing.duration, 2000.0);

        child.set("transition", "color 1s ease");
        child.reset_property("transition-duration", Some(&parent));
        child.reset_property("transition-delay", Some(&parent));
        assert_eq!(
            Declarations::computed_property(Some(&child), "transition-duration").as_deref(),
            Some("0.4s, 0.6s")
        );
        assert_eq!(
            Declarations::computed_property(Some(&child), "transition-delay").as_deref(),
            Some("0.05s, 0s")
        );

        // Inheriting from an empty parent resets child shorthand-derived longhand to CSS initial.
        let empty_parent = Declarations::default();
        child.reset_property("animation-duration", Some(&empty_parent));
        assert_eq!(
            Declarations::computed_property(Some(&child), "animation-duration").as_deref(),
            Some("0s")
        );
    }

    #[test]
    fn explicit_paint_keyframes_sample_over_paint_server_base() {
        let mut st = ComputedStyle::default();
        st.set_fill_url(Some("url(#g)".into()));
        st.set_stroke_url(Some("url(#s)".into()));
        let ctx = UnitContext::default();
        let frames = vec![
            Frame {
                offset: 0.0,
                easing: "linear".into(),
                values: vec![
                    ("fill".into(), "rgb(255, 0, 0)".into()),
                    ("stroke".into(), "rgb(0, 255, 0)".into()),
                ],
            },
            Frame {
                offset: 1.0,
                easing: "linear".into(),
                values: vec![
                    ("fill".into(), "rgb(0, 0, 255)".into()),
                    ("stroke".into(), "rgb(0, 0, 255)".into()),
                ],
            },
        ];

        for (t, exp_fill, exp_stroke) in [
            (0.0, CssColor::rgb(255, 0, 0), CssColor::rgb(0, 255, 0)),
            (0.5, CssColor::rgb(128, 0, 128), CssColor::rgb(0, 128, 128)),
            (1.0, CssColor::rgb(0, 0, 255), CssColor::rgb(0, 0, 255)),
        ] {
            let sampled = sample(&frames, t, &st, ctx, Some("linear"));
            let fill = sampled.iter().find(|(k, _)| k == "fill").map(|(_, v)| v.clone());
            let stroke = sampled.iter().find(|(k, _)| k == "stroke").map(|(_, v)| v.clone());
            assert_eq!(
                fill,
                Some(Value::SvgPaint(SvgPaint::Color(exp_fill), exp_fill)),
                "fill at t={t}"
            );
            assert_eq!(
                stroke,
                Some(Value::SvgPaint(SvgPaint::Color(exp_stroke), exp_stroke)),
                "stroke at t={t}"
            );
        }

        // Missing endpoint still skips non-interpolable paint-server base cleanly.
        let partial = vec![Frame {
            offset: 1.0,
            easing: "linear".into(),
            values: vec![("fill".into(), "rgb(0, 0, 255)".into())],
        }];
        let mid = sample(&partial, 0.5, &st, ctx, Some("linear"));
        assert!(mid.iter().all(|(k, _)| k != "fill"));
    }

    #[test]
    fn interpolated_box_shadow_preserves_current_color_dependency() {
        let mut st = ComputedStyle::default();
        st.color = CssColor::BLACK;
        let ctx = UnitContext::default();
        let a = Value::parse("box-shadow", "0px 0px 0px currentColor", &st, ctx).unwrap();
        let b = Value::parse("box-shadow", "0px 0px 10px", &st, ctx).unwrap();
        a.interpolate(b, 0.5).apply("box-shadow", &mut st);
        assert_eq!(st.box_shadows.len(), 1);
        assert_eq!(st.box_shadows[0].blur, 5.0);
        assert!(
            st.box_shadows[0].current_color,
            "currentColor must stay live when both endpoints use currentColor"
        );

        let fixed = Value::parse("box-shadow", "0px 0px 10px rgb(255, 0, 0)", &st, ctx).unwrap();
        let cur = Value::parse("box-shadow", "0px 0px 0px currentColor", &st, ctx).unwrap();
        cur.interpolate(fixed, 0.5).apply("box-shadow", &mut st);
        assert!(
            !st.box_shadows[0].current_color,
            "mixing currentColor with a fixed color resolves to a concrete interpolated color"
        );
    }

    #[test]
    fn applying_sampled_length_clears_intrinsic_size_metadata() {
        let mut st = ComputedStyle::default();
        st.width_intrinsic = IntrinsicSize::MinContent;
        st.min_width_intrinsic = IntrinsicSize::MaxContent;
        st.max_width_intrinsic = IntrinsicSize::FitContent;
        st.height_intrinsic = IntrinsicSize::MaxContent;

        Value::Length(LengthVal::Px(150.0)).apply("width", &mut st);
        Value::Length(LengthVal::Px(80.0)).apply("min-width", &mut st);
        Value::Length(LengthVal::Px(240.0)).apply("max-width", &mut st);
        Value::Length(LengthVal::Px(60.0)).apply("height", &mut st);

        assert_eq!(st.width, LengthVal::Px(150.0));
        assert_eq!(st.width_intrinsic, IntrinsicSize::None);
        assert_eq!(st.min_width_intrinsic, IntrinsicSize::None);
        assert_eq!(st.max_width_intrinsic, IntrinsicSize::None);
        assert_eq!(st.height_intrinsic, IntrinsicSize::None);
    }

    #[test]
    fn animated_svg_paint_preserves_current_color_dependency() {
        let mut st = ComputedStyle::default();
        st.color = CssColor::BLACK;
        let ctx = UnitContext::default();
        let frames = vec![
            Frame {
                offset: 0.0,
                easing: "linear".into(),
                values: vec![
                    ("color".into(), "rgb(255, 0, 0)".into()),
                    ("fill".into(), "currentColor".into()),
                    ("stroke".into(), "currentColor".into()),
                ],
            },
            Frame {
                offset: 1.0,
                easing: "linear".into(),
                values: vec![
                    ("color".into(), "rgb(0, 0, 255)".into()),
                    ("fill".into(), "currentColor".into()),
                    ("stroke".into(), "currentColor".into()),
                ],
            },
        ];
        for (k, v) in sample(&frames, 0.5, &st, ctx, Some("linear")) {
            v.apply(&k, &mut st);
        }
        assert_eq!(st.color, CssColor::rgb(128, 0, 128));
        assert_eq!(st.fill, SvgPaint::CurrentColor);
        assert_eq!(st.stroke, SvgPaint::CurrentColor);
        assert_eq!(st.fill.rgba(st.color), Some([128, 0, 128, 255]));
        assert_eq!(st.stroke.rgba(st.color), Some([128, 0, 128, 255]));
    }

    #[test]
    fn discrete_display_interpolation_and_transition_behavior() {
        use crate::Display;

        // Non-none <-> non-none flips at 50%.
        assert_eq!(
            Value::Display(Display::Grid).interpolate(Value::Display(Display::Flex), 0.3),
            Value::Display(Display::Grid)
        );
        assert_eq!(
            Value::Display(Display::Grid).interpolate(Value::Display(Display::Flex), 0.5),
            Value::Display(Display::Flex)
        );
        // Non-none -> none stays non-none until p >= 1.0.
        assert_eq!(
            Value::Display(Display::Flex).interpolate(Value::Display(Display::None), 0.7),
            Value::Display(Display::Flex)
        );
        assert_eq!(
            Value::Display(Display::Flex).interpolate(Value::Display(Display::None), 1.0),
            Value::Display(Display::None)
        );
        // None -> non-none becomes non-none for any p > 0.0.
        assert_eq!(
            Value::Display(Display::None).interpolate(Value::Display(Display::Flex), 0.0),
            Value::Display(Display::None)
        );
        assert_eq!(
            Value::Display(Display::None).interpolate(Value::Display(Display::Flex), 0.3),
            Value::Display(Display::Flex)
        );

        // Negative overshoot progress must sample the 0% keyframe, not the underlying style.
        let mut st = ComputedStyle::default();
        st.display = Display::Block;
        let frames = vec![
            Frame {
                offset: 0.0,
                easing: "linear".into(),
                values: vec![("display".into(), "grid".into())],
            },
            Frame {
                offset: 1.0,
                easing: "linear".into(),
                values: vec![("display".into(), "flex".into())],
            },
        ];
        let sampled = sample(&frames, -0.3, &st, UnitContext::default(), Some("linear"));
        assert_eq!(sampled, vec![("display".into(), Value::Display(Display::Grid))]);

        // `transition-behavior: allow-discrete` parses via both shorthand and longhand.
        let mut decl = Declarations::default();
        decl.set("transition", "display 1s allow-discrete");
        let t = decl.transitions();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].name, "display");
        assert!(t[0].allow_discrete);
        assert_eq!(
            Declarations::computed_property(Some(&decl), "transition-behavior").as_deref(),
            Some("allow-discrete")
        );
        decl.set("transition-behavior", "normal");
        assert!(!decl.transitions()[0].allow_discrete);
    }
}
