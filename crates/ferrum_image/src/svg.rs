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
            "display" if value.eq_ignore_ascii_case("none") => {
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

/// Anti-aliased SDF capsule stroke rasterizer for crisp smooth lines & curves.
fn rasterize_stroke(
    img: &mut RgbaImage,
    subpaths: &[(Vec<(f32, f32)>, bool)],
    col: impl Fn(f32, f32) -> [u8; 4],
    stroke_width: f32,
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
            let x0 = (a.0.min(b.0) - pad).floor().max(0.0) as i32;
            let y0 = (a.1.min(b.1) - pad).floor().max(0.0) as i32;
            let x1 = (a.0.max(b.0) + pad).ceil().min(img.width as f32) as i32;
            let y1 = (a.1.max(b.1) + pad).ceil().min(img.height as f32) as i32;

            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            let cost = (x1 - x0) as usize * (y1 - y0) as usize;
            if cost > *remaining {
                *remaining = 0;
                return;
            }
            *remaining -= cost;
            let abx = b.0 - a.0;
            let aby = b.1 - a.1;
            let ab_len2 = (abx * abx + aby * aby).max(1e-6);

            for py in y0..y1 {
                let fy = py as f32 + 0.5;
                for px in x0..x1 {
                    let fx = px as f32 + 0.5;
                    let t = (((fx - a.0) * abx + (fy - a.1) * aby) / ab_len2).clamp(0.0, 1.0);
                    let dx = fx - (a.0 + t * abx);
                    let dy = fy - (a.1 + t * aby);
                    let dist = (dx * dx + dy * dy).sqrt();
                    let cov = (half_w + 0.5 - dist).clamp(0.0, 1.0);
                    if cov > 0.002 {
                        blend_pixel(img, px, py, col(fx, fy), cov);
                    }
                }
            }
        }
    }
}
