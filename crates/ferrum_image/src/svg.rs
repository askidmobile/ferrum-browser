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

#[derive(Clone)]
struct SvgStyle {
    fill: Option<[u8; 4]>,
    fill_rule_evenodd: bool,
    stroke: Option<[u8; 4]>,
    stroke_width: f32,
    opacity: f32,
    transform: Affine2D,
}

impl Default for SvgStyle {
    fn default() -> Self {
        Self {
            fill: Some([0, 0, 0, 255]),
            fill_rule_evenodd: false,
            stroke: None,
            stroke_width: 1.0,
            opacity: 1.0,
            transform: Affine2D::default(),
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
    let text = std::str::from_utf8(bytes).map_err(|_| String::from("SVG is not valid UTF-8"))?;
    let svg_pos = text
        .find("<svg")
        .ok_or_else(|| String::from("Missing <svg> root element"))?;

    let mut pos = svg_pos;
    let mut style_stack = vec![SvgStyle::default()];
    let mut img: Option<RgbaImage> = None;
    let mut skip_depth = 0usize;

    while pos < text.len() {
        let Some(lt_rel) = text[pos..].find('<') else {
            break;
        };
        pos += lt_rel;
        if text[pos..].starts_with("<!--") {
            if let Some(end) = text[pos + 4..].find("-->") {
                pos += 4 + end + 3;
                continue;
            }
            break;
        }
        if text[pos..].starts_with("<?") || text[pos..].starts_with("<!") {
            if let Some(end) = text[pos + 2..].find('>') {
                pos += 2 + end + 1;
                continue;
            }
            break;
        }

        let Some(gt_rel) = find_tag_close(&text[pos..]) else {
            break;
        };
        let raw_tag = text[pos + 1..pos + gt_rel].trim();
        pos += gt_rel + 1;

        if let Some(close_name) = raw_tag.strip_prefix('/') {
            let name = close_name.trim().to_ascii_lowercase();
            if matches!(
                name.as_str(),
                "defs" | "clippath" | "mask" | "symbol" | "pattern" | "title" | "desc" | "metadata"
            ) {
                skip_depth = skip_depth.saturating_sub(1);
                continue;
            }
            if skip_depth == 0 && (name == "g" || name == "svg") && style_stack.len() > 1 {
                style_stack.pop();
            }
            continue;
        }

        let self_closing = raw_tag.ends_with('/');
        let clean = raw_tag.trim_end_matches('/').trim();
        let (tag_name, attr_str) = match clean.find(char::is_whitespace) {
            Some(i) => (clean[..i].to_ascii_lowercase(), &clean[i..]),
            None => (clean.to_ascii_lowercase(), ""),
        };
        if matches!(
            tag_name.as_str(),
            "defs" | "clippath" | "mask" | "symbol" | "pattern" | "title" | "desc" | "metadata"
        ) {
            if !self_closing {
                skip_depth += 1;
            }
            continue;
        }
        if skip_depth > 0 {
            continue;
        }
        let attrs = parse_xml_attrs(attr_str);

        if tag_name == "svg" && img.is_none() {
            let mut vb = [0.0f32, 0.0, 0.0, 0.0];
            let mut has_vb = false;
            if let Some(vbs) = get_attr(&attrs, "viewBox") {
                let nums = parse_numbers(vbs);
                if nums.len() >= 4 && nums[2] > 0.0 && nums[3] > 0.0 {
                    vb = [nums[0], nums[1], nums[2], nums[3]];
                    has_vb = true;
                }
            }
            let attr_w = get_attr(&attrs, "width").and_then(parse_svg_len);
            let attr_h = get_attr(&attrs, "height").and_then(parse_svg_len);

            let base_w = attr_w
                .or(if has_vb { Some(vb[2]) } else { None })
                .unwrap_or(64.0)
                .max(1.0);
            let base_h = attr_h
                .or(if has_vb { Some(vb[3]) } else { None })
                .unwrap_or(64.0)
                .max(1.0);

            let out_w = target_w.unwrap_or(base_w.round() as u32).clamp(1, 2048);
            let out_h = target_h.unwrap_or(base_h.round() as u32).clamp(1, 2048);

            let (vx, vy, vw, vh) = if has_vb {
                (vb[0], vb[1], vb[2], vb[3])
            } else {
                (0.0, 0.0, base_w, base_h)
            };
            let raw_sx = (out_w as f32) / vw.max(0.001);
            let raw_sy = (out_h as f32) / vh.max(0.001);
            let par_none = get_attr(&attrs, "preserveAspectRatio")
                .map(|v| v.trim().eq_ignore_ascii_case("none"))
                .unwrap_or(false);
            let (sx, sy, off_x, off_y) = if par_none {
                (raw_sx, raw_sy, 0.0, 0.0)
            } else {
                let s = raw_sx.min(raw_sy);
                let ox = ((out_w as f32) - vw * s) * 0.5;
                let oy = ((out_h as f32) - vh * s) * 0.5;
                (s, s, ox, oy)
            };

            let mut root_style = apply_style_attrs(&style_stack[0], &attrs, current_color);
            root_style.transform = Affine2D {
                m: [sx, 0.0, 0.0, sy, off_x - vx * sx, off_y - vy * sy],
            }
            .then(root_style.transform);
            style_stack.push(root_style);
            img = Some(RgbaImage::new(out_w, out_h));
            continue;
        }

        let Some(surface) = img.as_mut() else {
            continue;
        };
        let parent_style = style_stack.last().unwrap().clone();
        let style = apply_style_attrs(&parent_style, &attrs, current_color);

        if tag_name == "g" {
            if !self_closing {
                style_stack.push(style);
            }
            continue;
        }

        let mut subpaths: Vec<(Vec<(f32, f32)>, bool)> = Vec::new();
        match tag_name.as_str() {
            "rect" => {
                let x = get_attr(&attrs, "x").and_then(parse_svg_len).unwrap_or(0.0);
                let y = get_attr(&attrs, "y").and_then(parse_svg_len).unwrap_or(0.0);
                let w = get_attr(&attrs, "width").and_then(parse_svg_len).unwrap_or(0.0);
                let h = get_attr(&attrs, "height").and_then(parse_svg_len).unwrap_or(0.0);
                if w > 0.0 && h > 0.0 {
                    subpaths.push((vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)], true));
                }
            }
            "circle" | "ellipse" => {
                let cx = get_attr(&attrs, "cx").and_then(parse_svg_len).unwrap_or(0.0);
                let cy = get_attr(&attrs, "cy").and_then(parse_svg_len).unwrap_or(0.0);
                let (rx, ry) = if tag_name == "circle" {
                    let r = get_attr(&attrs, "r").and_then(parse_svg_len).unwrap_or(0.0);
                    (r, r)
                } else {
                    (
                        get_attr(&attrs, "rx").and_then(parse_svg_len).unwrap_or(0.0),
                        get_attr(&attrs, "ry").and_then(parse_svg_len).unwrap_or(0.0),
                    )
                };
                if rx > 0.0 && ry > 0.0 {
                    let steps = 40;
                    let mut pts = Vec::with_capacity(steps);
                    for i in 0..steps {
                        let a = (i as f32 / steps as f32) * 2.0 * PI;
                        pts.push((cx + rx * a.cos(), cy + ry * a.sin()));
                    }
                    subpaths.push((pts, true));
                }
            }
            "line" => {
                let x1 = get_attr(&attrs, "x1").and_then(parse_svg_len).unwrap_or(0.0);
                let y1 = get_attr(&attrs, "y1").and_then(parse_svg_len).unwrap_or(0.0);
                let x2 = get_attr(&attrs, "x2").and_then(parse_svg_len).unwrap_or(0.0);
                let y2 = get_attr(&attrs, "y2").and_then(parse_svg_len).unwrap_or(0.0);
                subpaths.push((vec![(x1, y1), (x2, y2)], false));
            }
            "polyline" | "polygon" => {
                if let Some(pstr) = get_attr(&attrs, "points") {
                    let nums = parse_numbers(pstr);
                    let mut pts = Vec::with_capacity(nums.len() / 2);
                    for pair in nums.chunks_exact(2) {
                        pts.push((pair[0], pair[1]));
                    }
                    if pts.len() >= 2 {
                        subpaths.push((pts, tag_name == "polygon"));
                    }
                }
            }
            "path" => {
                if let Some(d) = get_attr(&attrs, "d") {
                    subpaths = parse_svg_path(d);
                }
            }
            _ => {}
        }

        if !subpaths.is_empty() {
            // Transform points to pixel space
            let mut tx_paths = Vec::with_capacity(subpaths.len());
            for (pts, closed) in subpaths {
                let tpts: Vec<(f32, f32)> = pts
                    .into_iter()
                    .map(|(x, y)| style.transform.apply(x, y))
                    .filter(|(x, y)| x.is_finite() && y.is_finite())
                    .collect();
                if tpts.len() >= 2 {
                    tx_paths.push((tpts, closed));
                }
            }

            if let Some(mut fill_col) = style.fill {
                fill_col[3] = ((fill_col[3] as f32) * style.opacity).round().clamp(0.0, 255.0) as u8;
                if fill_col[3] > 0 && tag_name != "line" {
                    rasterize_fill(surface, &tx_paths, fill_col, style.fill_rule_evenodd);
                }
            }
            if let Some(mut stroke_col) = style.stroke {
                stroke_col[3] =
                    ((stroke_col[3] as f32) * style.opacity).round().clamp(0.0, 255.0) as u8;
                let sw = (style.stroke_width * style.transform.avg_scale()).max(0.75);
                if stroke_col[3] > 0 && sw > 0.0 {
                    rasterize_stroke(surface, &tx_paths, stroke_col, sw);
                }
            }
        }
    }

    img.ok_or_else(|| String::from("Failed to rasterize SVG"))
}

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
    while i < bytes.len() {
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

fn apply_style_attrs(
    parent: &SvgStyle,
    attrs: &[(String, String)],
    current_color: [u8; 4],
) -> SvgStyle {
    let mut st = parent.clone();
    let mut all_props: Vec<(String, String)> = attrs.to_vec();
    if let Some(inline_style) = get_attr(attrs, "style") {
        for decl in inline_style.split(';') {
            if let Some((k, v)) = decl.split_once(':') {
                all_props.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
    }

    for (k, v) in &all_props {
        let kl = k.to_ascii_lowercase();
        match kl.as_str() {
            "fill" => st.fill = parse_svg_paint(v, current_color),
            "fill-rule" => {
                let lv = v.trim().to_ascii_lowercase();
                if lv == "evenodd" {
                    st.fill_rule_evenodd = true;
                } else if lv == "nonzero" {
                    st.fill_rule_evenodd = false;
                }
            }
            "stroke" => st.stroke = parse_svg_paint(v, current_color),
            "stroke-width" => {
                if let Some(w) = parse_svg_len(v) {
                    st.stroke_width = w;
                }
            }
            "opacity" => {
                if let Ok(op) = v.trim().parse::<f32>() {
                    st.opacity *= op.clamp(0.0, 1.0);
                }
            }
            "fill-opacity" => {
                if let (Some(c), Ok(op)) = (st.fill.as_mut(), v.trim().parse::<f32>()) {
                    c[3] = ((c[3] as f32) * op.clamp(0.0, 1.0)).round() as u8;
                }
            }
            "transform" => {
                st.transform = st.transform.then(parse_svg_transform(v));
            }
            _ => {}
        }
    }
    st
}

fn parse_svg_paint(val: &str, current_color: [u8; 4]) -> Option<[u8; 4]> {
    let v = val.trim();
    if v.eq_ignore_ascii_case("none") || v.eq_ignore_ascii_case("transparent") {
        return None;
    }
    if v.eq_ignore_ascii_case("currentColor") {
        return Some(current_color);
    }
    if let Some(hex) = v.strip_prefix('#') {
        let bytes = hex.as_bytes();
        return match bytes.len() {
            3 => {
                let r = hex_nib(bytes[0])? * 17;
                let g = hex_nib(bytes[1])? * 17;
                let b = hex_nib(bytes[2])? * 17;
                Some([r, g, b, 255])
            }
            6 => {
                let r = (hex_nib(bytes[0])? << 4) | hex_nib(bytes[1])?;
                let g = (hex_nib(bytes[2])? << 4) | hex_nib(bytes[3])?;
                let b = (hex_nib(bytes[4])? << 4) | hex_nib(bytes[5])?;
                Some([r, g, b, 255])
            }
            8 => {
                let r = (hex_nib(bytes[0])? << 4) | hex_nib(bytes[1])?;
                let g = (hex_nib(bytes[2])? << 4) | hex_nib(bytes[3])?;
                let b = (hex_nib(bytes[4])? << 4) | hex_nib(bytes[5])?;
                let a = (hex_nib(bytes[6])? << 4) | hex_nib(bytes[7])?;
                Some([r, g, b, a])
            }
            _ => None,
        };
    }
    if let Some(inner) = v.strip_prefix("rgb(").and_then(|s| s.strip_suffix(')')) {
        let nums = parse_numbers(inner);
        if nums.len() >= 3 {
            return Some([
                nums[0].clamp(0.0, 255.0) as u8,
                nums[1].clamp(0.0, 255.0) as u8,
                nums[2].clamp(0.0, 255.0) as u8,
                255,
            ]);
        }
    }
    if let Some(inner) = v.strip_prefix("rgba(").and_then(|s| s.strip_suffix(')')) {
        let nums = parse_numbers(inner);
        if nums.len() >= 4 {
            return Some([
                nums[0].clamp(0.0, 255.0) as u8,
                nums[1].clamp(0.0, 255.0) as u8,
                nums[2].clamp(0.0, 255.0) as u8,
                (nums[3].clamp(0.0, 1.0) * 255.0) as u8,
            ]);
        }
    }
    match v.to_ascii_lowercase().as_str() {
        "black" => Some([0, 0, 0, 255]),
        "white" => Some([255, 255, 255, 255]),
        "red" => Some([239, 68, 68, 255]),
        "green" => Some([34, 197, 94, 255]),
        "blue" => Some([59, 130, 246, 255]),
        "yellow" | "gold" => Some([250, 204, 21, 255]),
        "orange" => Some([249, 115, 22, 255]),
        "purple" => Some([168, 85, 247, 255]),
        "cyan" => Some([6, 182, 212, 255]),
        "gray" | "grey" => Some([128, 128, 128, 255]),
        _ => Some(current_color),
    }
}

fn hex_nib(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|v| v as u8)
}

fn parse_svg_len(s: &str) -> Option<f32> {
    let trimmed = s
        .trim()
        .trim_end_matches("px")
        .trim_end_matches("pt")
        .trim_end_matches('%');
    trimmed.parse::<f32>().ok()
}

fn parse_svg_transform(s: &str) -> Affine2D {
    let mut out = Affine2D::default();
    let mut rest = s.trim();
    while let Some(open) = rest.find('(') {
        let name = rest[..open].trim().to_ascii_lowercase();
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
        while i < bytes.len()
            && (bytes[i].is_ascii_whitespace() || bytes[i] == b',')
        {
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
            if let Ok(v) = s[start..i].parse::<f32>() {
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
        while *idx < bytes.len()
            && (bytes[*idx].is_ascii_whitespace() || bytes[*idx] == b',')
        {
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
            d[start..*idx].parse::<f32>().ok()
        } else {
            None
        }
    };

    let read_flag = |idx: &mut usize| -> Option<bool> {
        while *idx < bytes.len()
            && (bytes[*idx].is_ascii_whitespace() || bytes[*idx] == b',')
        {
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

    while i < bytes.len() && subpaths.len() < 4096 && cur_pts.len() < 32768 {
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

        match cmd {
            b'M' | b'm' => {
                let Some(mut x) = read_num(&mut i) else { break };
                let Some(mut y) = read_num(&mut i) else { break };
                if cmd == b'm' {
                    x += cx;
                    y += cy;
                }
                if cur_pts.len() >= 2 {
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
                let (Some(mut x1), Some(mut y1), Some(mut x2), Some(mut y2), Some(mut x), Some(mut y)) = (
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                ) else {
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
                let (Some(rx), Some(ry), Some(rot), Some(large_arc), Some(sweep), Some(mut x), Some(mut y)) = (
                    read_num(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                    read_flag(&mut i),
                    read_flag(&mut i),
                    read_num(&mut i),
                    read_num(&mut i),
                ) else {
                    break;
                };
                if cmd == b'a' {
                    x += cx;
                    y += cy;
                }
                flatten_arc((cx, cy), rx, ry, rot, large_arc, sweep, (x, y), &mut cur_pts);
                cx = x;
                cy = y;
                prev_ctrl = None;
            }
            b'Z' | b'z' => {
                cx = start_x;
                cy = start_y;
                if cur_pts.len() >= 2 {
                    subpaths.push((std::mem::take(&mut cur_pts), true));
                } else {
                    cur_pts.clear();
                }
                prev_ctrl = None;
            }
            _ => break,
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
    col: [u8; 4],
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
                let (ymin, ymax, dir) = if y0 < y1 {
                    (y0, y1, 1)
                } else {
                    (y1, y0, -1)
                };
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
                blend_pixel(img, px as i32, py, col, cov);
            }
        }
    }
}

/// Anti-aliased SDF capsule stroke rasterizer for crisp smooth lines & curves.
fn rasterize_stroke(
    img: &mut RgbaImage,
    subpaths: &[(Vec<(f32, f32)>, bool)],
    col: [u8; 4],
    stroke_width: f32,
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
                        blend_pixel(img, px, py, col, cov);
                    }
                }
            }
        }
    }
}
