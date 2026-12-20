//! Scratch-built SVG XML & `<path d="...">` vector rasterizer.
//!
//! Renders standalone `.svg` images, `data:image/svg+xml` icons, and inline `<svg>` elements
//! into anti-aliased `RgbaImage` surfaces.

use crate::RgbaImage;
use std::f32::consts::PI;

#[derive(Clone, Copy)]
struct Affine2D {
    m: [f32; 6], // [a, b, c, d, e, f]
}

impl Default for Affine2D {
    fn default() -> Self {
        Self {
            m: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        }
    }
}

impl Affine2D {
    fn apply(&self, x: f32, y: f32) -> (f32, f32) {
        (
            self.m[0] * x + self.m[2] * y + self.m[4],
            self.m[1] * x + self.m[3] * y + self.m[5],
        )
    }

    fn then(&self, rhs: Affine2D) -> Affine2D {
        Affine2D {
            m: [
                self.m[0] * rhs.m[0] + self.m[2] * rhs.m[1],
                self.m[1] * rhs.m[0] + self.m[3] * rhs.m[1],
                self.m[0] * rhs.m[2] + self.m[2] * rhs.m[3],
                self.m[1] * rhs.m[2] + self.m[3] * rhs.m[3],
                self.m[0] * rhs.m[4] + self.m[2] * rhs.m[5] + self.m[4],
                self.m[1] * rhs.m[4] + self.m[3] * rhs.m[5] + self.m[5],
            ],
        }
    }

    fn avg_scale(&self) -> f32 {
        ((self.m[0] * self.m[0] + self.m[1] * self.m[1]).sqrt()
            + (self.m[2] * self.m[2] + self.m[3] * self.m[3]).sqrt())
            * 0.5
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum PointerEvents {
    #[default]
    VisiblePainted,
    VisibleFill,
    VisibleStroke,
    Visible,
    Painted,
    Fill,
    Stroke,
    All,
    None,
}

impl PointerEvents {
    fn from_css(pe: ferrum_css::PointerEvents) -> Self {
        match pe {
            ferrum_css::PointerEvents::None => Self::None,
            ferrum_css::PointerEvents::Auto | ferrum_css::PointerEvents::VisiblePainted => {
                Self::VisiblePainted
            }
            ferrum_css::PointerEvents::VisibleFill => Self::VisibleFill,
            ferrum_css::PointerEvents::VisibleStroke => Self::VisibleStroke,
            ferrum_css::PointerEvents::Visible => Self::Visible,
            ferrum_css::PointerEvents::Painted => Self::Painted,
            ferrum_css::PointerEvents::Fill => Self::Fill,
            ferrum_css::PointerEvents::Stroke => Self::Stroke,
            ferrum_css::PointerEvents::All => Self::All,
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "auto" | "visiblepainted" => Some(Self::VisiblePainted),
            "visiblefill" => Some(Self::VisibleFill),
            "visiblestroke" => Some(Self::VisibleStroke),
            "visible" => Some(Self::Visible),
            "painted" => Some(Self::Painted),
            "fill" => Some(Self::Fill),
            "stroke" => Some(Self::Stroke),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum StrokeLineCap {
    #[default]
    Butt,
    Round,
    Square,
}

fn parse_stroke_linecap(value: &str) -> Option<StrokeLineCap> {
    if value.eq_ignore_ascii_case("butt") {
        Some(StrokeLineCap::Butt)
    } else if value.eq_ignore_ascii_case("round") {
        Some(StrokeLineCap::Round)
    } else if value.eq_ignore_ascii_case("square") {
        Some(StrokeLineCap::Square)
    } else {
        None
    }
}

#[derive(Clone)]
struct SvgStyle {
    fill: Option<[u8; 4]>,
    fill_rule_evenodd: bool,
    color: [u8; 4],
    viewport: (f32, f32),
    fill_alpha: f32,
    stroke_alpha: f32,
    fill_link: Option<std::rc::Rc<str>>,
    stroke_link: Option<std::rc::Rc<str>>,
    stroke: Option<[u8; 4]>,
    stroke_width: f32,
    stroke_linecap: StrokeLineCap,
    stroke_dasharray: Vec<f32>,
    stroke_dashoffset: f32,
    opacity: f32,
    visible: bool,
    pointer_events: PointerEvents,
    transform: Affine2D,
    font_size: f32,
    text_anchor: u8,
    dominant_baseline: u8,
}

impl Default for SvgStyle {
    fn default() -> Self {
        Self {
            fill: Some([0, 0, 0, 255]),
            fill_rule_evenodd: false,
            color: [0, 0, 0, 255],
            viewport: (64., 64.),
            fill_alpha: 1.,
            stroke_alpha: 1.,
            fill_link: None,
            stroke_link: None,
            stroke: None,
            stroke_width: 1.0,
            stroke_linecap: StrokeLineCap::Butt,
            stroke_dasharray: Vec::new(),
            stroke_dashoffset: 0.0,
            opacity: 1.0,
            visible: true,
            pointer_events: PointerEvents::VisiblePainted,
            transform: Affine2D::default(),
            font_size: 16.0,
            text_anchor: 0,
            dominant_baseline: 0,
        }
    }
}

pub fn decode_svg(bytes: &[u8]) -> Result<RgbaImage, String> {
    decode_svg_sized(bytes, None, None, [20, 22, 28, 255])
}

pub fn decode_svg_with_intrinsic(bytes: &[u8]) -> Result<(RgbaImage, (bool, bool)), String> {
    scene::decode_with_intrinsic(bytes)
}

/// Inspects the root `<svg>` element (including cascaded `<style>` rules and inline `style=""`
/// declarations) to determine whether it declares definite non-percentage `width` and `height`
/// dimensions (as opposed to a `viewBox`-only SVG that defines only an intrinsic aspect ratio
/// per SVG 2 §7.12 / CSS Images 3 §5.2).
pub fn svg_has_intrinsic_dimensions(bytes: &[u8]) -> (bool, bool) {
    if let Some(flags) = scene::root_intrinsic_dimensions(bytes) {
        return flags;
    }
    let prefix_len = bytes.len().min(8192);
    let text = match std::str::from_utf8(&bytes[..prefix_len]) {
        Ok(s) => s,
        Err(e) => match std::str::from_utf8(&bytes[..e.valid_up_to()]) {
            Ok(s) => s,
            Err(_) => return (true, true),
        },
    };
    let lower = text.to_ascii_lowercase();
    let Some(svg_pos) = lower.find("<svg") else {
        return (true, true);
    };
    let rest = &text[svg_pos + 4..];
    if !rest
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_whitespace() || c == '>' || c == '/')
    {
        return (true, true);
    }
    let Some(close) = find_tag_close(rest) else {
        return (true, true);
    };
    let attrs = parse_xml_attrs(rest[..close].trim_end_matches('/'));
    let has_viewbox = get_attr(&attrs, "viewBox").is_some_and(|vb| {
        let mut nums = vb
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|s| !s.is_empty());
        let (Some(a), Some(b), Some(c), Some(d), None) = (
            nums.next().and_then(|s| s.parse::<f32>().ok()),
            nums.next().and_then(|s| s.parse::<f32>().ok()),
            nums.next().and_then(|s| s.parse::<f32>().ok()),
            nums.next().and_then(|s| s.parse::<f32>().ok()),
            nums.next(),
        ) else {
            return false;
        };
        a.is_finite() && b.is_finite() && c.is_finite() && d.is_finite() && c > 0.0 && d > 0.0
    });
    if !has_viewbox {
        return (true, true);
    }
    let is_definite = |val: Option<&str>| -> bool {
        let Some(v) = val.map(str::trim) else {
            return false;
        };
        !v.is_empty()
            && !v.ends_with('%')
            && !v.eq_ignore_ascii_case("auto")
            && parse_svg_len(v).is_some_and(|n| n.is_finite() && n > 0.0)
    };
    (
        is_definite(get_attr(&attrs, "width")),
        is_definite(get_attr(&attrs, "height")),
    )
}

pub fn decode_svg_sized(
    bytes: &[u8],
    target_w: Option<u32>,
    target_h: Option<u32>,
    current_color: [u8; 4],
) -> Result<RgbaImage, String> {
    decode_styled_svg(bytes, target_w, target_h, current_color, &[])
}

/// Optional host CSS cascade, one entry per opening element in DOM order.
/// External SVG images use presentation attributes and their own inline style.
#[derive(Clone, Default)]
pub struct Presentation {
    pub box_style: Option<ferrum_css::ComputedStyle>,
    pub inline_root: bool,
    pub color: Option<[u8; 4]>,
    pub fill: Option<[u8; 4]>,
    pub stroke: Option<[u8; 4]>,
    pub hidden: bool,
}

pub fn decode_styled_svg(
    bytes: &[u8],
    target_w: Option<u32>,
    target_h: Option<u32>,
    current_color: [u8; 4],
    styles: &[Presentation],
) -> Result<RgbaImage, String> {
    scene::decode(bytes, target_w, target_h, current_color, styles)
}

mod scene;
pub use scene::inline::{InlineSvg, SvgSprites};

fn find_tag_close(s: &str) -> Option<usize> {
    let mut quote: Option<u8> = None;
    for (i, b) in s.bytes().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(i);
        }
    }
    None
}

fn parse_xml_attrs(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && out.len() < 1024 {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && bytes[i] != b'=' && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i == start {
            break;
        }
        let key = s[start..i].to_string();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            let vstart = i;
            while i < bytes.len() && bytes[i] != q {
                i += 1;
            }
            out.push((key, s[vstart..i].to_string()));
            if i < bytes.len() {
                i += 1;
            }
        } else {
            let vstart = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            out.push((key, s[vstart..i].to_string()));
        }
    }
    out
}

fn get_attr<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn baseline(value: &str, inherited: u8) -> u8 {
    match value.to_ascii_lowercase().as_str() {
        "middle" | "central" => 1,
        "hanging" | "text-top" | "text-before-edge" | "before-edge" => 2,
        "mathematical" => 3,
        "auto" | "alphabetic" | "baseline" | "ideographic" | "text-bottom" | "text-after-edge" => 0,
        _ => inherited,
    }
}

fn apply_style_attrs(
    parent: &SvgStyle,
    attrs: &[(String, String)],
    css: &Presentation,
) -> SvgStyle {
    let mut st = parent.clone();
    // The parent composites its own layer after all children have painted.
    st.opacity = 1.;
    st.color = css
        .color
        .or_else(|| {
            attrs
                .iter()
                .rev()
                .find(|(k, _)| k.eq_ignore_ascii_case("color"))
                .and_then(|(_, v)| parse_svg_paint(v, parent.color))
        })
        .unwrap_or(parent.color);
    if let Some(fill) = css.fill {
        st.fill = Some(fill);
        st.fill_link = None;
    }
    if let Some(stroke) = css.stroke {
        st.stroke = Some(stroke);
        st.stroke_link = None;
    }
    if let Some(style) = &css.box_style
        && style.font_size > 0.
        && style.font_size.is_finite()
    {
        st.font_size = style.font_size.clamp(0.5, 2048.0);
    }
    let mut transform = None;
    let mut hidden = css.hidden;
    for (k, v) in attrs {
        let value = v.trim();
        if value.eq_ignore_ascii_case("inherit") {
            continue;
        }
        match k.to_ascii_lowercase().as_str() {
            "fill" if css.fill.is_none() => {
                st.fill_link = scene::fragment(value)
                    .filter(|s| s.len() <= 4096)
                    .map(Into::into);
                st.fill = parse_svg_paint(value, st.color);
            }
            "fill-rule" => {
                if value.eq_ignore_ascii_case("evenodd") {
                    st.fill_rule_evenodd = true
                } else if value.eq_ignore_ascii_case("nonzero") {
                    st.fill_rule_evenodd = false
                }
            }
            "stroke" if css.stroke.is_none() => {
                st.stroke_link = scene::fragment(value)
                    .filter(|s| s.len() <= 4096)
                    .map(Into::into);
                st.stroke = parse_svg_paint(value, st.color);
            }
            "stroke-width" => {
                let basis = st.viewport.0.hypot(st.viewport.1) * std::f32::consts::FRAC_1_SQRT_2;
                if let Some(w) = scene::size(value, basis) {
                    st.stroke_width = w
                }
            }
            "stroke-linecap" => {
                if let Some(cap) = parse_stroke_linecap(value) {
                    st.stroke_linecap = cap;
                }
            }
            "stroke-dashoffset" => {
                let basis = st.viewport.0.hypot(st.viewport.1) * std::f32::consts::FRAC_1_SQRT_2;
                if let Some(d) = scene::size(value, basis) {
                    st.stroke_dashoffset = d;
                }
            }
            "stroke-dasharray" => {
                if value.eq_ignore_ascii_case("none") {
                    st.stroke_dasharray.clear();
                } else {
                    let basis = st.viewport.0.hypot(st.viewport.1) * std::f32::consts::FRAC_1_SQRT_2;
                    let mut list = Vec::new();
                    let mut ok = true;
                    for tok in value
                        .split(|c: char| c == ',' || c.is_ascii_whitespace())
                        .filter(|s| !s.is_empty())
                    {
                        if list.len() >= 128 {
                            break;
                        }
                        if let Some(v) = scene::size(tok, basis).filter(|&v| v >= 0.) {
                            list.push(v);
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    if ok && !list.is_empty() {
                        st.stroke_dasharray = list;
                    }
                }
            }
            "opacity" | "fill-opacity" | "stroke-opacity" => {
                if let Some(op) = scene::size(value, 1.) {
                    let op = op.clamp(0., 1.);
                    if k.eq_ignore_ascii_case("opacity") {
                        st.opacity = op
                    } else if k.eq_ignore_ascii_case("fill-opacity") {
                        st.fill_alpha = op
                    } else {
                        st.stroke_alpha = op
                    }
                }
            }
            "font-size" => {
                if let Some(fs) = parse_svg_font_size(value, parent.font_size) {
                    st.font_size = fs;
                }
            }
            "text-anchor" => {
                if value.eq_ignore_ascii_case("middle") {
                    st.text_anchor = 1;
                } else if value.eq_ignore_ascii_case("end") {
                    st.text_anchor = 2;
                } else if value.eq_ignore_ascii_case("start") {
                    st.text_anchor = 0;
                }
            }
            "dominant-baseline" | "alignment-baseline" => {
                st.dominant_baseline = baseline(value, st.dominant_baseline);
            }
            "display" if css.box_style.is_none() && value.eq_ignore_ascii_case("none") => {
                hidden = true;
                st.visible = false;
            }
            "visibility" => {
                if value.eq_ignore_ascii_case("hidden") || value.eq_ignore_ascii_case("collapse") {
                    hidden = true;
                    st.visible = false;
                } else if value.eq_ignore_ascii_case("visible") {
                    st.visible = true;
                }
            }
            "pointer-events" => {
                if let Some(pe) = PointerEvents::parse(value) {
                    st.pointer_events = pe;
                }
            }
            "transform" => transform = Some(parse_svg_transform(value)),
            _ => {}
        }
    }
    if let Some(t) = transform {
        st.transform = parent.transform.then(t)
    }
    if let Some(style) = &css.box_style {
        // CSS opacity on an inline root is applied by the layout painter.
        st.opacity = if css.inline_root { 1. } else { style.opacity };
        if style.display == ferrum_css::Display::None || style.visibility_hidden {
            st.visible = false;
        } else if !hidden {
            st.visible = true;
        }
        if let Some(pe) = style.pointer_events {
            st.pointer_events = PointerEvents::from_css(pe);
        } else if style.pointer_events_none {
            st.pointer_events = PointerEvents::None;
        }
        // Presentation attributes participate in the cascade with zero
        // specificity. Author rules and inline style win over those attributes.
        if let Some(v) = &style.vector {
            st.fill_alpha = v.fill_opacity.unwrap_or(st.fill_alpha);
            st.stroke_alpha = v.stroke_opacity.unwrap_or(st.stroke_alpha);
            if let Some(width) = &v.stroke_width {
                let basis = st.viewport.0.hypot(st.viewport.1) * std::f32::consts::FRAC_1_SQRT_2;
                st.stroke_width = width.resolve_or(basis, st.stroke_width).max(0.);
            }
            if let Some(cap) = v.stroke_linecap.and_then(parse_stroke_linecap) {
                st.stroke_linecap = cap;
            }
            if let Some(offset) = &v.stroke_dashoffset {
                let basis = st.viewport.0.hypot(st.viewport.1) * std::f32::consts::FRAC_1_SQRT_2;
                st.stroke_dashoffset = offset.resolve_or(basis, st.stroke_dashoffset);
            }
            if let Some(dash) = &v.stroke_dasharray {
                let basis = st.viewport.0.hypot(st.viewport.1) * std::f32::consts::FRAC_1_SQRT_2;
                st.stroke_dasharray = dash
                    .iter()
                    .filter_map(|d| d.resolve(basis).filter(|&x| x.is_finite() && x >= 0.))
                    .collect();
            }
            if let Some(rule) = v.fill_rule {
                st.fill_rule_evenodd = rule == "evenodd";
            }
            if let Some(anchor) = v.text_anchor {
                st.text_anchor = match anchor { "middle" => 1, "end" => 2, _ => 0 };
            }
            if let Some(alignment) = v.dominant_baseline {
                st.dominant_baseline = baseline(alignment, st.dominant_baseline);
            }
        }
    }
    if hidden {
        st.opacity = 0.;
        st.visible = false;
    }
    st
}
fn apply_alpha(mut color: [u8; 4], alpha: f32) -> [u8; 4] {
    color[3] = (color[3] as f32 * alpha).round() as u8;
    color
}
fn parse_svg_paint(val: &str, [r, g, b, a]: [u8; 4]) -> Option<[u8; 4]> {
    let value = val.trim();
    let fallback = if value.starts_with("url(") {
        value.split_once(')')?.1.trim()
    } else {
        value
    };
    ferrum_css::values::parse_color(fallback, ferrum_css::CssColor::rgba(r, g, b, a))
        .map(|v| v.to_rgba_array())
}

fn parse_svg_len(s: &str) -> Option<f32> {
    let trimmed = s
        .trim()
        .trim_end_matches("px")
        .trim_end_matches("pt")
        .trim_end_matches('%');
    trimmed.parse::<f32>().ok().filter(|x| x.is_finite())
}

fn parse_svg_font_size(raw: &str, parent_size: f32) -> Option<f32> {
    let s = raw.trim();
    let lower = s.to_ascii_lowercase();
    let val = match lower.as_str() {
        "xx-small" => 9.0,
        "x-small" => 10.0,
        "small" => 13.0,
        "medium" => 16.0,
        "large" => 18.0,
        "x-large" => 24.0,
        "xx-large" => 32.0,
        "smaller" => parent_size * 0.833,
        "larger" => parent_size * 1.2,
        _ => {
            if let Some(num) = lower.strip_suffix("rem") {
                num.trim().parse::<f32>().ok()? * 16.0
            } else if let Some(num) = lower.strip_suffix("em") {
                num.trim().parse::<f32>().ok()? * parent_size
            } else if let Some(num) = lower.strip_suffix('%') {
                num.trim().parse::<f32>().ok()? * 0.01 * parent_size
            } else if let Some(num) = lower.strip_suffix("pt") {
                num.trim().parse::<f32>().ok()? * (4.0 / 3.0)
            } else if let Some(num) = lower.strip_suffix("px") {
                num.trim().parse::<f32>().ok()?
            } else {
                lower.parse::<f32>().ok()?
            }
        }
    };
    (val.is_finite() && val > 0.0).then(|| val.clamp(0.5, 2048.0))
}

fn parse_svg_transform(s: &str) -> Affine2D {
    let mut out = Affine2D::default();
    let mut rest = s.trim();
    while let Some(open) = rest.find('(') {
        let name = rest[..open]
            .trim()
            .trim_start_matches(',')
            .trim()
            .to_ascii_lowercase();
        let Some(close) = rest[open + 1..].find(')') else {
            break;
        };
        let args = parse_numbers(&rest[open + 1..open + 1 + close]);
        rest = rest[open + 1 + close + 1..].trim();
        let next = match name.as_str() {
            "translate" => {
                let tx = args.first().copied().unwrap_or(0.0);
                let ty = args.get(1).copied().unwrap_or(0.0);
                Affine2D {
                    m: [1.0, 0.0, 0.0, 1.0, tx, ty],
                }
            }
            "scale" => {
                let sx = args.first().copied().unwrap_or(1.0);
                let sy = args.get(1).copied().unwrap_or(sx);
                Affine2D {
                    m: [sx, 0.0, 0.0, sy, 0.0, 0.0],
                }
            }
            "rotate" => {
                let deg = args.first().copied().unwrap_or(0.0);
                let rad = deg * PI / 180.0;
                let (sn, cs) = rad.sin_cos();
                let cx = args.get(1).copied().unwrap_or(0.0);
                let cy = args.get(2).copied().unwrap_or(0.0);
                Affine2D {
                    m: [1.0, 0.0, 0.0, 1.0, cx, cy],
                }
                .then(Affine2D {
                    m: [cs, sn, -sn, cs, 0.0, 0.0],
                })
                .then(Affine2D {
                    m: [1.0, 0.0, 0.0, 1.0, -cx, -cy],
                })
            }
            "skewx" if !args.is_empty() => Affine2D {
                m: [1., 0., args[0].to_radians().tan(), 1., 0., 0.],
            },
            "skewy" if !args.is_empty() => Affine2D {
                m: [1., args[0].to_radians().tan(), 0., 1., 0., 0.],
            },
            "matrix" if args.len() >= 6 => Affine2D {
                m: [args[0], args[1], args[2], args[3], args[4], args[5]],
            },
            _ => Affine2D::default(),
        };
        out = out.then(next);
    }
    out
}

fn parse_numbers(s: &str) -> Vec<f32> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        if bytes[i] == b'+' || bytes[i] == b'-' {
            i += 1;
        }
        let mut seen_dot = false;
        while i < bytes.len() {
            let b = bytes[i];
            if b.is_ascii_digit() {
                i += 1;
            } else if b == b'.' && !seen_dot {
                seen_dot = true;
                i += 1;
            } else if (b == b'e' || b == b'E') && i > start {
                i += 1;
                if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                    i += 1;
                }
            } else {
                break;
            }
        }
        if i > start {
            if let Ok(v) = s[start..i].parse::<f32>()
                && v.is_finite()
                && out.len() < 524288
            {
                out.push(v);
            } else {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Parses SVG `<path d="...">` commands into flattened polyline subpaths.
pub fn parse_svg_path(d: &str) -> Vec<(Vec<(f32, f32)>, bool)> {
    let mut subpaths = Vec::new();
    let mut cur_pts: Vec<(f32, f32)> = Vec::new();
    let mut cx = 0.0f32;
    let mut cy = 0.0f32;
    let mut start_x = 0.0f32;
    let mut start_y = 0.0f32;
    let mut prev_ctrl: Option<(f32, f32)> = None;

    let bytes = d.as_bytes();
    let mut i = 0usize;
    let mut cmd = b'M';

    let read_num = |idx: &mut usize| -> Option<f32> {
        while *idx < bytes.len() && (bytes[*idx].is_ascii_whitespace() || bytes[*idx] == b',') {
            *idx += 1;
        }
        if *idx >= bytes.len() || bytes[*idx].is_ascii_alphabetic() {
            return None;
        }
        let start = *idx;
        if bytes[*idx] == b'+' || bytes[*idx] == b'-' {
            *idx += 1;
        }
        let mut seen_dot = false;
        while *idx < bytes.len() {
            let b = bytes[*idx];
            if b.is_ascii_digit() {
                *idx += 1;
            } else if b == b'.' && !seen_dot {
                seen_dot = true;
                *idx += 1;
            } else if (b == b'e' || b == b'E') && *idx > start {
                *idx += 1;
                if *idx < bytes.len() && (bytes[*idx] == b'+' || bytes[*idx] == b'-') {
                    *idx += 1;
                }
            } else {
                break;
            }
        }
        if *idx > start {
            d[start..*idx].parse::<f32>().ok().filter(|v| v.is_finite())
        } else {
            None
        }
    };

    let read_flag = |idx: &mut usize| -> Option<bool> {
        while *idx < bytes.len() && (bytes[*idx].is_ascii_whitespace() || bytes[*idx] == b',') {
            *idx += 1;
        }
        if *idx < bytes.len() && (bytes[*idx] == b'0' || bytes[*idx] == b'1') {
            let f = bytes[*idx] == b'1';
            *idx += 1;
            Some(f)
        } else {
            None
        }
    };

    if bytes.len() > 1 << 20 {
        return subpaths;
    }
    let mut completed = 0;
    let mut last_curve = 0u8;
    while i < bytes.len()
        && subpaths.len() < 4096
        && cur_pts.len() < 32768
        && completed + cur_pts.len() < 262144
    {
        let iteration_start = i;
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i].is_ascii_alphabetic() {
            cmd = bytes[i];
            i += 1;
        }

        let curve = match cmd.to_ascii_lowercase() {
            b'c' | b's' => 1,
            b'q' | b't' => 2,
            _ => 0,
        };
        if curve != last_curve {
            prev_ctrl = None;
        }
        last_curve = curve;
        match cmd {
            b'M' | b'm' => {
                let Some(mut x) = read_num(&mut i) else { break };
                let Some(mut y) = read_num(&mut i) else { break };
                if cmd == b'm' {
                    x += cx;
                    y += cy;
                }
                if cur_pts.len() >= 2 {
                    completed += cur_pts.len();
                    subpaths.push((std::mem::take(&mut cur_pts), false));
                } else {
                    cur_pts.clear();
                }
                cx = x;
                cy = y;
                start_x = x;
                start_y = y;
                cur_pts.push((cx, cy));
                prev_ctrl = None;
                cmd = if cmd == b'm' { b'l' } else { b'L' };
            }
            b'L' | b'l' => {
                let Some(mut x) = read_num(&mut i) else { break };
                let Some(mut y) = read_num(&mut i) else { break };
                if cmd == b'l' {
                    x += cx;
                    y += cy;
                }
                cx = x;
                cy = y;
                cur_pts.push((cx, cy));
                prev_ctrl = None;
            }
            b'H' | b'h' => {
                let Some(mut x) = read_num(&mut i) else { break };
                if cmd == b'h' {
                    x += cx;
                }
                cx = x;
                cur_pts.push((cx, cy));
                prev_ctrl = None;
            }
            b'V' | b'v' => {
                let Some(mut y) = read_num(&mut i) else { break };
                if cmd == b'v' {
                    y += cy;
                }
                cy = y;
                cur_pts.push((cx, cy));
                prev_ctrl = None;
            }
            b'C' | b'c' => {
                let (
                    Some(mut x1),
                    Some(mut y1),
                    Some(mut x2),
                    Some(mut y2),
                    Some(mut x),
                    Some(mut y),
                ) = (
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                )
                else {
                    break;
                };
                if cmd == b'c' {
                    x1 += cx;
                    y1 += cy;
                    x2 += cx;
                    y2 += cy;
                    x += cx;
                    y += cy;
                }
                flatten_cubic((cx, cy), (x1, y1), (x2, y2), (x, y), &mut cur_pts);
                cx = x;
                cy = y;
                prev_ctrl = Some((x2, y2));
            }
            b'S' | b's' => {
                let (Some(mut x2), Some(mut y2), Some(mut x), Some(mut y)) = (
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                ) else {
                    break;
                };
                if cmd == b's' {
                    x2 += cx;
                    y2 += cy;
                    x += cx;
                    y += cy;
                }
                let (x1, y1) = match prev_ctrl {
                    Some((px, py)) => (2.0 * cx - px, 2.0 * cy - py),
                    None => (cx, cy),
                };
                flatten_cubic((cx, cy), (x1, y1), (x2, y2), (x, y), &mut cur_pts);
                cx = x;
                cy = y;
                prev_ctrl = Some((x2, y2));
            }
            b'Q' | b'q' => {
                let (Some(mut x1), Some(mut y1), Some(mut x), Some(mut y)) = (
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                ) else {
                    break;
                };
                if cmd == b'q' {
                    x1 += cx;
                    y1 += cy;
                    x += cx;
                    y += cy;
                }
                flatten_quad((cx, cy), (x1, y1), (x, y), &mut cur_pts);
                cx = x;
                cy = y;
                prev_ctrl = Some((x1, y1));
            }
            b'T' | b't' => {
                let (Some(mut x), Some(mut y)) = (read_num(&mut i), read_num(&mut i)) else {
                    break;
                };
                if cmd == b't' {
                    x += cx;
                    y += cy;
                }
                let (x1, y1) = match prev_ctrl {
                    Some((px, py)) => (2.0 * cx - px, 2.0 * cy - py),
                    None => (cx, cy),
                };
                flatten_quad((cx, cy), (x1, y1), (x, y), &mut cur_pts);
                cx = x;
                cy = y;
                prev_ctrl = Some((x1, y1));
            }
            b'A' | b'a' => {
                let (
                    Some(rx),
                    Some(ry),
                    Some(rot),
                    Some(large_arc),
                    Some(sweep),
                    Some(mut x),
                    Some(mut y),
                ) = (
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_flag(&mut i),
                    read_flag(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                )
                else {
                    break;
                };
                if cmd == b'a' {
                    x += cx;
                    y += cy;
                }
                flatten_arc(
                    (cx, cy),
                    rx,
                    ry,
                    rot,
                    large_arc,
                    sweep,
                    (x, y),
                    &mut cur_pts,
                );
                cx = x;
                cy = y;
                prev_ctrl = None;
            }
            b'Z' | b'z' => {
                cx = start_x;
                cy = start_y;
                if cur_pts.len() >= 2 {
                    completed += cur_pts.len();
                    subpaths.push((std::mem::take(&mut cur_pts), true));
                } else {
                    cur_pts.clear();
                }
                prev_ctrl = None;
            }
            _ => break,
        }
        if i <= iteration_start {
            break;
        }
    }

    if cur_pts.len() >= 2 {
        subpaths.push((cur_pts, false));
    }
    subpaths
}

fn flatten_quad(p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), out: &mut Vec<(f32, f32)>) {
    let steps = 12;
    for s in 1..=steps {
        let t = s as f32 / steps as f32;
        let mt = 1.0 - t;
        let x = mt * mt * p0.0 + 2.0 * mt * t * p1.0 + t * t * p2.0;
        let y = mt * mt * p0.1 + 2.0 * mt * t * p1.1 + t * t * p2.1;
        out.push((x, y));
    }
}

fn flatten_cubic(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    out: &mut Vec<(f32, f32)>,
) {
    let steps = 16;
    for s in 1..=steps {
        let t = s as f32 / steps as f32;
        let mt = 1.0 - t;
        let x = mt * mt * mt * p0.0
            + 3.0 * mt * mt * t * p1.0
            + 3.0 * mt * t * t * p2.0
            + t * t * t * p3.0;
        let y = mt * mt * mt * p0.1
            + 3.0 * mt * mt * t * p1.1
            + 3.0 * mt * t * t * p2.1
            + t * t * t * p3.1;
        out.push((x, y));
    }
}

#[allow(clippy::too_many_arguments)]
fn flatten_arc(
    p0: (f32, f32),
    mut rx: f32,
    mut ry: f32,
    x_axis_rot_deg: f32,
    large_arc: bool,
    sweep: bool,
    p1: (f32, f32),
    out: &mut Vec<(f32, f32)>,
) {
    rx = rx.abs();
    ry = ry.abs();
    if rx < 1e-4 || ry < 1e-4 || ((p0.0 - p1.0).abs() < 1e-5 && (p0.1 - p1.1).abs() < 1e-5) {
        out.push(p1);
        return;
    }
    let phi = x_axis_rot_deg * PI / 180.0;
    let (sin_phi, cos_phi) = phi.sin_cos();
    let dx2 = (p0.0 - p1.0) * 0.5;
    let dy2 = (p0.1 - p1.1) * 0.5;
    let x1p = cos_phi * dx2 + sin_phi * dy2;
    let y1p = -sin_phi * dx2 + cos_phi * dy2;

    let lam = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry);
    if lam > 1.0 {
        let s = lam.sqrt();
        rx *= s;
        ry *= s;
    }

    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let num = (rx2 * ry2 - rx2 * y1p * y1p - ry2 * x1p * x1p).max(0.0);
    let den = (rx2 * y1p * y1p + ry2 * x1p * x1p).max(1e-7);
    let sign = if large_arc == sweep { -1.0 } else { 1.0 };
    let coef = sign * (num / den).sqrt();
    let cxp = coef * (rx * y1p / ry);
    let cyp = coef * (-ry * x1p / rx);

    let cx = cos_phi * cxp - sin_phi * cyp + (p0.0 + p1.0) * 0.5;
    let cy = sin_phi * cxp + cos_phi * cyp + (p0.1 + p1.1) * 0.5;

    let ux = (x1p - cxp) / rx;
    let uy = (y1p - cyp) / ry;
    let vx = (-x1p - cxp) / rx;
    let vy = (-y1p - cyp) / ry;

    let theta1 = uy.atan2(ux);
    let mut dtheta = (ux * vy - uy * vx).atan2(ux * vx + uy * vy);
    if !sweep && dtheta > 0.0 {
        dtheta -= 2.0 * PI;
    } else if sweep && dtheta < 0.0 {
        dtheta += 2.0 * PI;
    }

    let steps = ((dtheta.abs() / (PI / 12.0)).ceil() as usize).clamp(4, 48);
    for s in 1..=steps {
        let ang = theta1 + dtheta * (s as f32 / steps as f32);
        let (sa, ca) = ang.sin_cos();
        let x = cos_phi * rx * ca - sin_phi * ry * sa + cx;
        let y = sin_phi * rx * ca + cos_phi * ry * sa + cy;
        out.push((x, y));
    }
}

fn blend_pixel(img: &mut RgbaImage, x: i32, y: i32, col: [u8; 4], cov: f32) {
    if x < 0 || y < 0 || x >= img.width as i32 || y >= img.height as i32 {
        return;
    }
    let alpha = ((col[3] as f32) * cov.clamp(0.0, 1.0)) / 255.0;
    if alpha <= 0.002 {
        return;
    }
    let idx = (y as usize * img.width as usize + x as usize) * 4;
    let dst_a = img.data[idx + 3] as f32 / 255.0;
    let out_a = alpha + dst_a * (1.0 - alpha);
    if out_a <= 0.0001 {
        return;
    }
    for c in 0..3 {
        let src_c = col[c] as f32;
        let dst_c = img.data[idx + c] as f32;
        let res = (src_c * alpha + dst_c * dst_a * (1.0 - alpha)) / out_a;
        img.data[idx + c] = res.round().clamp(0.0, 255.0) as u8;
    }
    img.data[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// 4x vertical supersampled scanline polygon fill (supports both `nonzero` and `evenodd` rules).
fn rasterize_fill(
    img: &mut RgbaImage,
    subpaths: &[(Vec<(f32, f32)>, bool)],
    col: impl Fn(f32, f32) -> [u8; 4],
    even_odd: bool,
) {
    let mut edges: Vec<(f32, f32, f32, f32)> = Vec::new();
    let mut min_y = img.height as f32;
    let mut max_y = 0.0f32;

    for (pts, _) in subpaths {
        if pts.len() < 3 {
            continue;
        }
        for k in 0..pts.len() {
            let p0 = pts[k];
            let p1 = pts[(k + 1) % pts.len()];
            if (p0.1 - p1.1).abs() > 1e-5 {
                min_y = min_y.min(p0.1.min(p1.1));
                max_y = max_y.max(p0.1.max(p1.1));
                edges.push((p0.0, p0.1, p1.0, p1.1));
            }
        }
    }
    if edges.is_empty() {
        return;
    }

    let y_start = (min_y.floor() as i32).max(0);
    let y_end = (max_y.ceil() as i32).min(img.height as i32);
    let w = img.width as usize;
    let mut row_cov = vec![0.0f32; w];
    let mut crossings: Vec<(f32, i32)> = Vec::with_capacity(32);

    for py in y_start..y_end {
        row_cov.fill(0.0);
        for sub in 0..4 {
            let sy = py as f32 + (sub as f32 + 0.5) * 0.25;
            crossings.clear();
            for &(x0, y0, x1, y1) in &edges {
                let (ymin, ymax, dir) = if y0 < y1 { (y0, y1, 1) } else { (y1, y0, -1) };
                if sy >= ymin && sy < ymax {
                    let t = (sy - y0) / (y1 - y0);
                    crossings.push((x0 + t * (x1 - x0), dir));
                }
            }
            crossings.sort_by(|a, b| a.0.total_cmp(&b.0));

            let mut winding = 0i32;
            let mut inside = false;
            let mut span_start = 0.0f32;
            for &(x, dir) in &crossings {
                let was_inside = inside;
                winding += dir;
                inside = if even_odd {
                    (winding & 1) != 0
                } else {
                    winding != 0
                };
                if !was_inside && inside {
                    span_start = x;
                } else if was_inside && !inside {
                    let x0 = span_start.max(0.0);
                    let x1 = x.min(w as f32);
                    if x1 > x0 {
                        let ix0 = x0.floor() as usize;
                        let ix1 = (x1.ceil() as usize).min(w);
                        for px in ix0..ix1 {
                            let left = x0.max(px as f32);
                            let right = x1.min((px + 1) as f32);
                            if right > left {
                                row_cov[px] += (right - left) * 0.25;
                            }
                        }
                    }
                }
            }
        }

        for (px, &cov) in row_cov.iter().enumerate() {
            if cov > 0.002 {
                blend_pixel(
                    img,
                    px as i32,
                    py,
                    col(px as f32 + 0.5, py as f32 + 0.5),
                    cov,
                );
            }
        }
    }
}

/// Split polylines into visible dash segments according to SVG `stroke-dasharray`
/// and `stroke-dashoffset` (in user-space coordinates).
fn dash_subpaths(
    subpaths: &[(Vec<(f32, f32)>, bool)],
    dasharray: &[f32],
    dashoffset: f32,
    preserve_zero_dashes: bool,
) -> Vec<(Vec<(f32, f32)>, bool)> {
    let mut pattern = Vec::with_capacity(if dasharray.len() % 2 == 1 {
        dasharray.len() * 2
    } else {
        dasharray.len()
    });
    for &v in dasharray {
        if v.is_finite() && v >= 0.0 {
            pattern.push(v);
        }
    }
    if pattern.is_empty() {
        return subpaths.to_vec();
    }
    if pattern.len() % 2 == 1 {
        pattern.extend_from_within(..);
    }
    let period: f32 = pattern.iter().sum();
    if period <= 1e-4 || !period.is_finite() {
        return subpaths.to_vec();
    }
    let start_offset = dashoffset.rem_euclid(period);
    const MAX_DASH_SEGMENTS: usize = 8192;
    const MAX_DASH_STEPS: usize = 32_768;
    let mut out = Vec::new();
    let mut total_steps = 0usize;

    for (pts, closed) in subpaths {
        if pts.len() < 2 {
            continue;
        }
        let mut pat_idx = 0usize;
        let mut rem_in_pat = pattern[0];
        let mut advance = start_offset;
        for _ in 0..pattern.len() {
            if advance <= 0.0 {
                break;
            }
            if advance < rem_in_pat {
                rem_in_pat -= advance;
                break;
            }
            advance -= rem_in_pat;
            pat_idx = (pat_idx + 1) % pattern.len();
            rem_in_pat = pattern[pat_idx];
        }
        let mut drawing = pat_idx % 2 == 0;
        let mut cur: Vec<(f32, f32)> = Vec::new();
        let seg_count = if *closed { pts.len() } else { pts.len() - 1 };
        let mut any_nonzero_seg = false;

        for k in 0..seg_count {
            let mut a = pts[k];
            let b = pts[(k + 1) % pts.len()];
            let mut seg_len = (b.0 - a.0).hypot(b.1 - a.1);
            if seg_len <= 1e-5 {
                continue;
            }
            any_nonzero_seg = true;
            let dir_x = (b.0 - a.0) / seg_len;
            let dir_y = (b.1 - a.1) / seg_len;
            if drawing && cur.is_empty() {
                cur.push(a);
            }
            while seg_len > 1e-5 {
                if out.len() >= MAX_DASH_SEGMENTS || total_steps >= MAX_DASH_STEPS {
                    if drawing && cur.len() >= 2 {
                        out.push((cur, false));
                    }
                    return out;
                }
                total_steps += 1;
                if rem_in_pat <= 0.0 {
                    if drawing && cur.len() >= 2 {
                        out.push((std::mem::take(&mut cur), false));
                    } else if drawing && preserve_zero_dashes && cur.len() == 1 {
                        let p = cur[0];
                        cur.clear();
                        out.push((vec![p, p], false));
                    } else {
                        cur.clear();
                    }
                    pat_idx = (pat_idx + 1) % pattern.len();
                    rem_in_pat = pattern[pat_idx];
                    drawing = pat_idx % 2 == 0;
                    if drawing {
                        cur.push(a);
                    }
                    continue;
                }
                let step = seg_len.min(rem_in_pat);
                let next = if seg_len - step <= 1e-5 {
                    b
                } else {
                    (a.0 + dir_x * step, a.1 + dir_y * step)
                };
                if drawing {
                    cur.push(next);
                }
                a = next;
                seg_len -= step;
                rem_in_pat -= step;
                if rem_in_pat <= 0.0 {
                    if drawing && cur.len() >= 2 {
                        out.push((std::mem::take(&mut cur), false));
                    } else {
                        cur.clear();
                    }
                    pat_idx = (pat_idx + 1) % pattern.len();
                    rem_in_pat = pattern[pat_idx];
                    drawing = pat_idx % 2 == 0;
                    if drawing && seg_len > 1e-5 {
                        cur.push(a);
                    }
                }
            }
        }
        if !any_nonzero_seg && drawing && preserve_zero_dashes && !pts.is_empty() {
            if out.len() < MAX_DASH_SEGMENTS {
                out.push((vec![pts[0], pts[0]], false));
            }
        } else if drawing && cur.len() >= 2 {
            out.push((cur, false));
        }
    }
    out
}

/// Signed distance from `(fx, fy)` to a stroked segment `(a, b)` with half-width `half_w`
/// and `linecap` (shared between `rasterize_stroke` and SVG stroke hit-testing).
#[inline]
fn stroke_segment_sd(
    fx: f32,
    fy: f32,
    a: (f32, f32),
    ux: f32,
    uy: f32,
    ab_len: f32,
    half_w: f32,
    linecap: StrokeLineCap,
    open_start: bool,
    open_end: bool,
) -> f32 {
    let rx = fx - a.0;
    let ry = fy - a.1;
    let s = rx * ux + ry * uy;
    let d_perp = (rx * uy - ry * ux).abs();
    if s < 0.0 {
        if !open_start || linecap == StrokeLineCap::Round {
            (-s).hypot(d_perp) - half_w
        } else if linecap == StrokeLineCap::Butt {
            (-s).hypot((d_perp - half_w).max(0.0))
        } else {
            let ex = -s - half_w;
            let ey = d_perp - half_w;
            ex.max(0.0).hypot(ey.max(0.0)) + ex.max(ey).min(0.0)
        }
    } else if s > ab_len {
        let past = s - ab_len;
        if !open_end || linecap == StrokeLineCap::Round {
            past.hypot(d_perp) - half_w
        } else if linecap == StrokeLineCap::Butt {
            past.hypot((d_perp - half_w).max(0.0))
        } else {
            let ex = past - half_w;
            let ey = d_perp - half_w;
            ex.max(0.0).hypot(ey.max(0.0)) + ex.max(ey).min(0.0)
        }
    } else {
        let mut sd = d_perp - half_w;
        if open_start && linecap == StrokeLineCap::Butt {
            sd = sd.max(-s);
        }
        if open_end && linecap == StrokeLineCap::Butt {
            sd = sd.max(s - ab_len);
        }
        sd
    }
}

/// Anti-aliased SDF stroke rasterizer supporting butt, round, and square linecaps.
fn rasterize_stroke(
    img: &mut RgbaImage,
    subpaths: &[(Vec<(f32, f32)>, bool)],
    col: impl Fn(f32, f32) -> [u8; 4],
    stroke_width: f32,
    linecap: StrokeLineCap,
    remaining: &mut usize,
) {
    let half_w = stroke_width * 0.5;
    let pad = half_w + 1.2;

    for (pts, closed) in subpaths {
        if pts.len() < 2 {
            continue;
        }
        let seg_count = if *closed { pts.len() } else { pts.len() - 1 };
        for k in 0..seg_count {
            let a = pts[k];
            let b = pts[(k + 1) % pts.len()];
            let abx = b.0 - a.0;
            let aby = b.1 - a.1;
            let ab_len2 = abx * abx + aby * aby;
            let open_start = !*closed && k == 0;
            let open_end = !*closed && k + 1 == seg_count;

            if ab_len2 <= 1e-10 {
                if !(open_start && open_end) || linecap == StrokeLineCap::Butt {
                    continue;
                }
                let x0 = (a.0 - pad).floor().max(0.0) as i32;
                let y0 = (a.1 - pad).floor().max(0.0) as i32;
                let x1 = (a.0 + pad).ceil().min(img.width as f32) as i32;
                let y1 = (a.1 + pad).ceil().min(img.height as f32) as i32;
                if x1 <= x0 || y1 <= y0 {
                    continue;
                }
                let cost = (x1 - x0) as usize * (y1 - y0) as usize;
                if cost > *remaining {
                    *remaining = 0;
                    return;
                }
                *remaining -= cost;
                for py in y0..y1 {
                    let fy = py as f32 + 0.5;
                    for px in x0..x1 {
                        let fx = px as f32 + 0.5;
                        let dx = fx - a.0;
                        let dy = fy - a.1;
                        let dist = match linecap {
                            StrokeLineCap::Round => dx.hypot(dy),
                            StrokeLineCap::Square => dx.abs().max(dy.abs()),
                            StrokeLineCap::Butt => unreachable!(),
                        };
                        let cov = (half_w + 0.5 - dist).clamp(0.0, 1.0);
                        if cov > 0.002 {
                            blend_pixel(img, px, py, col(fx, fy), cov);
                        }
                    }
                }
                continue;
            }

            let ab_len = ab_len2.sqrt();
            let ux = abx / ab_len;
            let uy = aby / ab_len;
            let seg_pad = if linecap == StrokeLineCap::Square && (open_start || open_end) {
                half_w * (ux.abs() + uy.abs()) + 1.2
            } else {
                pad
            };
            let x0 = (a.0.min(b.0) - seg_pad).floor().max(0.0) as i32;
            let y0 = (a.1.min(b.1) - seg_pad).floor().max(0.0) as i32;
            let x1 = (a.0.max(b.0) + seg_pad).ceil().min(img.width as f32) as i32;
            let y1 = (a.1.max(b.1) + seg_pad).ceil().min(img.height as f32) as i32;

            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            let cost = (x1 - x0) as usize * (y1 - y0) as usize;
            if cost > *remaining {
                *remaining = 0;
                return;
            }
            *remaining -= cost;

            for py in y0..y1 {
                let fy = py as f32 + 0.5;
                for px in x0..x1 {
                    let fx = px as f32 + 0.5;
                    let sd = stroke_segment_sd(
                        fx, fy, a, ux, uy, ab_len, half_w, linecap, open_start, open_end,
                    );
                    let cov = (0.5 - sd).clamp(0.0, 1.0);
                    if cov > 0.002 {
                        blend_pixel(img, px, py, col(fx, fy), cov);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod dash_tests {
    use super::*;

    #[test]
    fn stroke_dasharray_and_dashoffset_shift_rendered_dashes() {
        let svg_a = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="10" viewBox="0 0 40 10">
            <line x1="0" y1="5" x2="40" y2="5" stroke="#ff0000" stroke-width="4" stroke-dasharray="10 10" stroke-dashoffset="0"/>
        </svg>"##;
        let svg_b = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="10" viewBox="0 0 40 10">
            <line x1="0" y1="5" x2="40" y2="5" stroke="#ff0000" stroke-width="4" stroke-dasharray="10 10" stroke-dashoffset="10"/>
        </svg>"##;
        let img_a = decode_svg_sized(svg_a, Some(40), Some(10), [0, 0, 0, 255]).unwrap();
        let img_b = decode_svg_sized(svg_b, Some(40), Some(10), [0, 0, 0, 255]).unwrap();
        let px = |img: &RgbaImage, x: u32, y: u32| -> [u8; 4] {
            let idx = ((y * img.width + x) * 4) as usize;
            [img.data[idx], img.data[idx + 1], img.data[idx + 2], img.data[idx + 3]]
        };
        // At offset 0: [0..10] is red dash, [10..20] is gap.
        assert!(px(&img_a, 5, 5)[3] > 200 && px(&img_a, 5, 5)[0] > 200);
        assert_eq!(px(&img_a, 15, 5)[3], 0);
        // At offset 10: [0..10] is gap, [10..20] is red dash.
        assert_eq!(px(&img_b, 5, 5)[3], 0);
        assert!(px(&img_b, 15, 5)[3] > 200 && px(&img_b, 15, 5)[0] > 200);
    }

    #[test]
    fn tiny_dash_pattern_entries_terminate_boundedly() {
        let tiny = vec![0.000009f32; 128];
        let paths = vec![(vec![(0.0, 5.0), (40.0, 5.0)], false)];
        let dashed = dash_subpaths(&paths, &tiny, 0.0, false);
        assert!(!dashed.is_empty());
        assert!(dashed.len() <= 8192);
        let dashed_round = dash_subpaths(&paths, &tiny, 0.0, true);
        assert!(!dashed_round.is_empty());
        assert!(dashed_round.len() <= 8192);
    }

    #[test]
    fn zero_length_dashes_render_round_and_square_caps_but_not_butt() {
        let alpha = |img: &RgbaImage, x: u32, y: u32| -> u8 {
            img.data[((y * img.width + x) * 4 + 3) as usize]
        };
        let svg_round = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="10" viewBox="0 0 40 10">
            <path d="M 0 5 L 40 5" fill="none" stroke="#ff0000" stroke-width="4" stroke-dasharray="0 10" stroke-linecap="round"/>
        </svg>"##;
        let img_round = decode_svg_sized(svg_round, Some(40), Some(10), [0, 0, 0, 255]).unwrap();
        for x in [0, 10, 20, 30] {
            assert!(
                alpha(&img_round, x, 5) > 200,
                "round-cap zero-length dash dot must be visible at x={x}"
            );
        }
        for x in [5, 15, 25, 35] {
            assert_eq!(
                alpha(&img_round, x, 5),
                0,
                "gap between zero-length dash dots must stay transparent at x={x}"
            );
        }

        // Offset shifts zero-length dots cleanly.
        let svg_shifted = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="10" viewBox="0 0 40 10">
            <path d="M 0 5 L 40 5" fill="none" stroke="#ff0000" stroke-width="4" stroke-dasharray="0 10" stroke-dashoffset="5" stroke-linecap="round"/>
        </svg>"##;
        let img_shifted =
            decode_svg_sized(svg_shifted, Some(40), Some(10), [0, 0, 0, 255]).unwrap();
        assert!(alpha(&img_shifted, 5, 5) > 200);
        assert!(alpha(&img_shifted, 15, 5) > 200);
        assert_eq!(alpha(&img_shifted, 10, 5), 0);

        // Square caps also render zero-length dots (with full square corners).
        let svg_square = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="10" viewBox="0 0 40 10">
            <path d="M 0 5 L 40 5" fill="none" stroke="#ff0000" stroke-width="4" stroke-dasharray="0 10" stroke-linecap="square"/>
        </svg>"##;
        let img_square =
            decode_svg_sized(svg_square, Some(40), Some(10), [0, 0, 0, 255]).unwrap();
        assert!(alpha(&img_square, 10, 5) > 200);
        assert!(
            alpha(&img_square, 8, 3) > 200 && alpha(&img_round, 8, 3) < 150,
            "square cap corner should be fuller than round cap corner"
        );

        // Dash-dot pattern (`10 5 0 5`) renders both dashes and zero-length dots.
        let svg_dash_dot = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="10" viewBox="0 0 40 10">
            <path d="M 0 5 L 40 5" fill="none" stroke="#ff0000" stroke-width="4" style="stroke-dasharray: 10 5 0 5; stroke-linecap: round"/>
        </svg>"##;
        let img_dd = decode_svg_sized(svg_dash_dot, Some(40), Some(10), [0, 0, 0, 255]).unwrap();
        assert!(alpha(&img_dd, 5, 5) > 200, "dash [0..10] visible");
        assert!(alpha(&img_dd, 15, 5) > 200, "dot at 15 visible");
        assert!(alpha(&img_dd, 25, 5) > 200, "dash [20..30] visible");
        assert!(alpha(&img_dd, 35, 5) > 200, "dot at 35 visible");

        // Butt caps (default) must NOT paint zero-length dashes.
        let svg_butt = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="10" viewBox="0 0 40 10">
            <path d="M 0 5 L 40 5" fill="none" stroke="#ff0000" stroke-width="4" stroke-dasharray="0 10"/>
        </svg>"##;
        let img_butt = decode_svg_sized(svg_butt, Some(40), Some(10), [0, 0, 0, 255]).unwrap();
        assert!(
            img_butt.data.chunks_exact(4).all(|px| px[3] == 0),
            "butt caps must leave zero-length dashes transparent"
        );

        // Diagonal strokes with square caps must expand raster bounds to include rotated cap corners.
        let svg_diag = br##"<svg xmlns="http://www.w3.org/2000/svg" width="150" height="150" viewBox="0 0 150 150">
            <line x1="50" y1="50" x2="100" y2="100" stroke="#ff0000" stroke-width="40" stroke-linecap="square"/>
        </svg>"##;
        let img_diag =
            decode_svg_sized(svg_diag, Some(150), Some(150), [0, 0, 0, 255]).unwrap();
        assert!(
            alpha(&img_diag, 24, 50) > 200,
            "rotated square cap corner at (24,50) must not be clipped by raster bounds"
        );
        assert!(
            alpha(&img_diag, 125, 100) > 200,
            "rotated square cap corner at (125,100) must not be clipped by raster bounds"
        );
    }

    #[test]
    fn stroke_dasharray_splits_in_user_space_before_nonuniform_scale() {
        // Horizontal line scaled (2, 1): user-space 10px dash becomes 20px dash -> (17, 10) opaque, (25, 10) gap.
        let svg_x = br##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="20" viewBox="0 0 80 20">
            <line x1="0" y1="10" x2="40" y2="10" stroke="#ff0000" stroke-width="4" stroke-dasharray="10 10" transform="scale(2,1)"/>
        </svg>"##;
        // Horizontal line scaled (1, 2): user-space 10px dash stays 10px wide along x -> (8, 10) opaque, (13, 10) gap.
        let svg_y = br##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="20" viewBox="0 0 80 20">
            <line x1="0" y1="5" x2="40" y2="5" stroke="#ff0000" stroke-width="4" stroke-dasharray="10 10" transform="scale(1,2)"/>
        </svg>"##;
        let img_x = decode_svg_sized(svg_x, Some(80), Some(20), [0, 0, 0, 255]).unwrap();
        let img_y = decode_svg_sized(svg_y, Some(80), Some(20), [0, 0, 0, 255]).unwrap();
        let alpha = |img: &RgbaImage, x: u32, y: u32| -> u8 {
            img.data[((y * img.width + x) * 4 + 3) as usize]
        };
        assert!(alpha(&img_x, 17, 10) > 200, "scale(2,1) pixel (17,10) must be inside 20px dash");
        assert_eq!(alpha(&img_x, 25, 10), 0, "scale(2,1) pixel (25,10) must be inside 20px gap");
        assert!(alpha(&img_y, 8, 10) > 200, "scale(1,2) pixel (8,10) must be inside 10px dash");
        assert_eq!(alpha(&img_y, 13, 10), 0, "scale(1,2) pixel (13,10) must be inside 10px gap");
    }
}
