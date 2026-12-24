//! Scratch-built HTML5 `<canvas>` 2D Rendering Context (`Canvas2dContext`).
//!
//! Supports full 2D affine transform stack (`save`/`restore`/`translate`/`rotate`/`scale`),
//! vector subpaths (`beginPath`, `moveTo`, `lineTo`, `arc`, `quadraticCurveTo`, `bezierCurveTo`,
//! `rect`, `closePath`, `fill`, `stroke`), linear/radial gradients, text rendering, and
//! `getImageData` / `putImageData` / `drawImage` / `toDataURL`.

mod bitmap;
mod clip;
mod dash;
mod text;
pub use clip::Clip;
pub use dash::LineDash;

use ferrum_image::RgbaImage;
use std::f32::consts::PI;

type Path = (Vec<(f32, f32)>, bool);

#[derive(Debug, Clone)]
pub enum PaintStyle {
    Solid([u8; 4]),
    LinearGradient {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        stops: Vec<(f32, [u8; 4])>,
    },
    RadialGradient {
        x0: f32,
        y0: f32,
        r0: f32,
        x1: f32,
        y1: f32,
        r1: f32,
        stops: Vec<(f32, [u8; 4])>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompositeOperation {
    #[default]
    SourceOver,
    SourceIn,
    SourceOut,
    SourceAtop,
    DestinationOver,
    DestinationIn,
    DestinationOut,
    DestinationAtop,
    Lighter,
    Copy,
    Xor,
}

impl CompositeOperation {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "source-over" => Self::SourceOver,
            "source-in" => Self::SourceIn,
            "source-out" => Self::SourceOut,
            "source-atop" => Self::SourceAtop,
            "destination-over" => Self::DestinationOver,
            "destination-in" => Self::DestinationIn,
            "destination-out" => Self::DestinationOut,
            "destination-atop" => Self::DestinationAtop,
            "lighter" => Self::Lighter,
            "copy" => Self::Copy,
            "xor" => Self::Xor,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SourceOver => "source-over",
            Self::SourceIn => "source-in",
            Self::SourceOut => "source-out",
            Self::SourceAtop => "source-atop",
            Self::DestinationOver => "destination-over",
            Self::DestinationIn => "destination-in",
            Self::DestinationOut => "destination-out",
            Self::DestinationAtop => "destination-atop",
            Self::Lighter => "lighter",
            Self::Copy => "copy",
            Self::Xor => "xor",
        }
    }

    /// These operators also rewrite pixels outside the new shape within the
    /// clipping region (to transparent or the old destination), so the whole
    /// region must be snapshotted before the first covered pixel is blended.
    fn rewrites_uncovered(self) -> bool {
        matches!(
            self,
            Self::SourceIn
                | Self::SourceOut
                | Self::DestinationIn
                | Self::DestinationAtop
                | Self::Copy
        )
    }
}

#[derive(Debug, Clone)]
pub struct CanvasState {
    pub transform: [f32; 6],
    pub fill_style: PaintStyle,
    pub stroke_style: PaintStyle,
    pub line_width: f32,
    pub line_dash: LineDash,
    pub line_dash_offset: f64,
    pub clip: Option<Clip>,
    pub global_alpha: f32,
    pub composite_operation: CompositeOperation,
    pub image_smoothing: bool,
    pub font_family: String,
    pub font_size: f32,
    pub font_weight: u16,
    pub font_italic: bool,
    pub text_align: String,
    pub text_baseline: &'static str,
}

impl Default for CanvasState {
    fn default() -> Self {
        Self {
            transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            fill_style: PaintStyle::Solid([0, 0, 0, 255]),
            stroke_style: PaintStyle::Solid([0, 0, 0, 255]),
            line_width: 1.0,
            line_dash: LineDash::default(),
            line_dash_offset: 0.,
            clip: None,
            global_alpha: 1.0,
            composite_operation: CompositeOperation::default(),
            image_smoothing: true,
            font_family: String::from("Segoe UI"),
            font_size: 14.0,
            font_weight: 400,
            font_italic: false,
            text_align: String::from("start"),
            text_baseline: "alphabetic",
        }
    }
}

struct CompositeBackup {
    left: i32,
    top: i32,
    width: usize,
    pixels: Vec<u8>,
}

pub struct Canvas2dContext {
    pub surface: RgbaImage,
    pub state: CanvasState,
    pub state_stack: Vec<CanvasState>,
    pub subpaths: Vec<(Vec<(f32, f32)>, bool)>,
    pub current_path: Vec<(f32, f32)>,
    composite_backup: Option<CompositeBackup>,
}

impl Canvas2dContext {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            surface: RgbaImage::new(width, height),
            state: CanvasState::default(),
            state_stack: Vec::new(),
            subpaths: Vec::new(),
            current_path: Vec::new(),
            composite_backup: None,
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        self.surface = RgbaImage::new(width, height);
        self.state = CanvasState::default();
        self.state_stack.clear();
        self.subpaths.clear();
        self.current_path.clear();
        self.composite_backup = None;
    }

    pub fn composite_operation(&self) -> &'static str {
        self.state.composite_operation.as_str()
    }

    /// Returns false for unknown values; the canvas specification keeps the
    /// previous operation in that case.
    pub fn set_composite_operation(&mut self, value: &str) -> bool {
        match CompositeOperation::parse(value) {
            Some(op) => {
                self.state.composite_operation = op;
                true
            }
            None => false,
        }
    }

    pub(super) fn begin_draw(&mut self) {
        self.composite_backup = None;
    }

    pub(super) fn end_draw(&mut self) {
        self.composite_backup = None;
    }

    fn snapshot_and_clear_clip_region(&mut self) {
        let [l, t, r, b] = self.clip_bounds();
        let left = l.clamp(0, self.surface.width as i32);
        let top = t.clamp(0, self.surface.height as i32);
        let right = r.clamp(0, self.surface.width as i32);
        let bottom = b.clamp(0, self.surface.height as i32);
        if left >= right || top >= bottom {
            return;
        }
        let width = (right - left) as usize;
        let height = (bottom - top) as usize;
        let stride = self.surface.width as usize;
        let mut pixels = Vec::with_capacity(width * height * 4);
        for y in top..bottom {
            let start = (y as usize * stride + left as usize) * 4;
            pixels.extend_from_slice(&self.surface.data[start..start + width * 4]);
        }
        for y in top..bottom {
            for x in left..right {
                let coverage = self
                    .state
                    .clip
                    .as_ref()
                    .map_or(1.0, |clip| clip.coverage(x, y));
                if coverage <= 0.0 {
                    continue;
                }
                let idx = (y as usize * stride + x as usize) * 4;
                if coverage >= 1.0 {
                    self.surface.data[idx..idx + 4].fill(0);
                } else {
                    let alpha = (self.surface.data[idx + 3] as f32 * (1.0 - coverage))
                        .round()
                        .clamp(0.0, 255.0) as u8;
                    if alpha == 0 {
                        self.surface.data[idx..idx + 4].fill(0);
                    } else {
                        self.surface.data[idx + 3] = alpha;
                    }
                }
            }
        }
        self.composite_backup = Some(CompositeBackup {
            left,
            top,
            width,
            pixels,
        });
    }

    fn snapshot_old_pixel(&self, x: i32, y: i32) -> Option<[u8; 4]> {
        let backup = self.composite_backup.as_ref()?;
        if x < backup.left || y < backup.top {
            return None;
        }
        let col = (x - backup.left) as usize;
        let row = (y - backup.top) as usize;
        if col >= backup.width || row >= backup.pixels.len() / (backup.width * 4) {
            return None;
        }
        let i = (row * backup.width + col) * 4;
        Some(backup.pixels[i..i + 4].try_into().unwrap())
    }

    #[inline]
    fn tx(&self, x: f32, y: f32) -> (f32, f32) {
        let m = &self.state.transform;
        (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
    }

    pub fn save(&mut self) {
        self.state_stack.push(self.state.clone());
    }

    pub fn restore(&mut self) {
        if let Some(prev) = self.state_stack.pop() {
            self.state = prev;
        }
    }

    pub fn reset_transform(&mut self) {
        self.state.transform = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    }

    pub fn set_transform(&mut self, a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) {
        self.state.transform = [a, b, c, d, e, f];
    }

    pub fn transform(&mut self, a: f32, b: f32, c: f32, d: f32, e: f32, f: f32) {
        let m = self.state.transform;
        self.state.transform = [
            m[0] * a + m[2] * b,
            m[1] * a + m[3] * b,
            m[0] * c + m[2] * d,
            m[1] * c + m[3] * d,
            m[0] * e + m[2] * f + m[4],
            m[1] * e + m[3] * f + m[5],
        ];
    }

    pub fn translate(&mut self, tx: f32, ty: f32) {
        self.transform(1.0, 0.0, 0.0, 1.0, tx, ty);
    }

    pub fn scale(&mut self, sx: f32, sy: f32) {
        self.transform(sx, 0.0, 0.0, sy, 0.0, 0.0);
    }

    pub fn rotate(&mut self, angle_rad: f32) {
        let (s, c) = angle_rad.sin_cos();
        self.transform(c, s, -s, c, 0.0, 0.0);
    }

    pub fn set_font(&mut self, css_font: &str) {
        let mut weight = 400u16;
        let mut italic = false;
        let mut size = 14.0f32;
        let mut family = String::from("Segoe UI");

        let parts: Vec<&str> = css_font.split_whitespace().collect();
        for (idx, &tok) in parts.iter().enumerate() {
            let low = tok.to_ascii_lowercase();
            if low == "bold" {
                weight = 700;
            } else if low == "italic" || low == "oblique" {
                italic = true;
            } else if let Some(px_str) = low.strip_suffix("px") {
                let clean_px = px_str.split('/').next().unwrap_or(px_str);
                if let Ok(v) = clean_px.parse::<f32>() {
                    size = v.clamp(4.0, 256.0);
                    if idx + 1 < parts.len() {
                        family = parts[idx + 1..]
                            .join(" ")
                            .split(',')
                            .next()
                            .unwrap_or("Segoe UI")
                            .trim()
                            .trim_matches(|c| c == '"' || c == '\'')
                            .to_owned();
                    }
                    break;
                }
            }
        }
        self.state.font_weight = weight;
        self.state.font_italic = italic;
        self.state.font_size = size;
        self.state.font_family = family;
    }

    pub fn clear_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let p0 = self.tx(x, y);
        let p1 = self.tx(x + w, y + h);
        if self.state.transform[1] != 0. || self.state.transform[2] != 0. {
            // A rotated rectangle can have opposite corners on a single
            // vertical line. Rasterize the actual quadrilateral in that case.
            let points = vec![p0, self.tx(x + w, y), p1, self.tx(x, y + h)];
            Self::rasterize_polygons(&[(points, true)], self.clip_bounds(), false, |x, y, cov| {
                self.clear_pixel(x, y, cov);
            });
            return;
        }
        let x0 = p0.0.min(p1.0).floor().max(0.0) as u32;
        let y0 = p0.1.min(p1.1).floor().max(0.0) as u32;
        let x1 = (p0.0.max(p1.0).ceil() as u32).min(self.surface.width);
        let y1 = (p0.1.max(p1.1).ceil() as u32).min(self.surface.height);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        for py in y0..y1 {
            let row = py as usize * self.surface.width as usize;
            if self.state.clip.is_some() {
                for px in x0..x1 {
                    self.clear_pixel(px as i32, py as i32, 1.);
                }
            } else {
                self.surface.data[(row + x0 as usize) * 4..(row + x1 as usize) * 4].fill(0);
            }
        }
    }

    fn clear_pixel(&mut self, x: i32, y: i32, coverage: f32) {
        let cov = self.state.clip.as_ref().map_or(coverage, |c| c.coverage(x, y) * coverage);
        if cov <= 0. {
            return;
        }
        let i = (y as usize * self.surface.width as usize + x as usize) * 4;
        let alpha = (self.surface.data[i + 3] as f32 * (1. - cov)).round() as u8;
        if alpha == 0 {
            self.surface.data[i..i + 4].fill(0);
        } else {
            self.surface.data[i + 3] = alpha;
        }
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite())
            || w == 0.0
            || h == 0.0
        {
            return;
        }
        let poly = vec![
            self.tx(x, y),
            self.tx(x + w, y),
            self.tx(x + w, y + h),
            self.tx(x, y + h),
        ];
        let paint = self.state.fill_style.clone();
        self.begin_draw();
        self.fill_polygons(&[(poly, true)], &paint);
        self.end_draw();
    }

    pub fn stroke_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
            return;
        }
        let poly = vec![
            self.tx(x, y),
            self.tx(x + w, y),
            self.tx(x + w, y + h),
            self.tx(x, y + h),
        ];
        let paint = self.state.stroke_style.clone();
        self.begin_draw();
        self.stroke_polylines(&[(poly, true)], &paint);
        self.end_draw();
    }

    pub fn begin_path(&mut self) {
        self.subpaths.clear();
        self.current_path.clear();
    }

    pub fn move_to(&mut self, x: f32, y: f32) {
        if self.current_path.len() >= 2 {
            self.subpaths
                .push((std::mem::take(&mut self.current_path), false));
        } else {
            self.current_path.clear();
        }
        self.current_path.push(self.tx(x, y));
    }

    pub fn line_to(&mut self, x: f32, y: f32) {
        self.current_path.push(self.tx(x, y));
    }

    pub fn close_path(&mut self) {
        if self.current_path.len() >= 2 {
            self.subpaths
                .push((std::mem::take(&mut self.current_path), true));
        }
    }

    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        if self.current_path.len() >= 2 {
            self.subpaths
                .push((std::mem::take(&mut self.current_path), false));
        } else {
            self.current_path.clear();
        }
        self.subpaths.push((
            vec![
                self.tx(x, y),
                self.tx(x + w, y),
                self.tx(x + w, y + h),
                self.tx(x, y + h),
            ],
            true,
        ));
    }

    pub fn quadratic_curve_to(&mut self, cpx: f32, cpy: f32, x: f32, y: f32) {
        let p0 = self.current_path.last().copied().unwrap_or_else(|| self.tx(cpx, cpy));
        let p1 = self.tx(cpx, cpy);
        let p2 = self.tx(x, y);
        let steps = 16;
        for s in 1..=steps {
            let t = s as f32 / steps as f32;
            let mt = 1.0 - t;
            self.current_path.push((
                mt * mt * p0.0 + 2.0 * mt * t * p1.0 + t * t * p2.0,
                mt * mt * p0.1 + 2.0 * mt * t * p1.1 + t * t * p2.1,
            ));
        }
    }

    pub fn bezier_curve_to(
        &mut self,
        cp1x: f32,
        cp1y: f32,
        cp2x: f32,
        cp2y: f32,
        x: f32,
        y: f32,
    ) {
        let p0 = self
            .current_path
            .last()
            .copied()
            .unwrap_or_else(|| self.tx(cp1x, cp1y));
        let p1 = self.tx(cp1x, cp1y);
        let p2 = self.tx(cp2x, cp2y);
        let p3 = self.tx(x, y);
        let steps = 20;
        for s in 1..=steps {
            let t = s as f32 / steps as f32;
            let mt = 1.0 - t;
            self.current_path.push((
                mt * mt * mt * p0.0
                    + 3.0 * mt * mt * t * p1.0
                    + 3.0 * mt * t * t * p2.0
                    + t * t * t * p3.0,
                mt * mt * mt * p0.1
                    + 3.0 * mt * mt * t * p1.1
                    + 3.0 * mt * t * t * p2.1
                    + t * t * t * p3.1,
            ));
        }
    }

    pub fn arc(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        start_angle: f32,
        end_angle: f32,
        anticlockwise: bool,
    ) {
        let r = radius.max(0.0);
        let mut sweep = end_angle - start_angle;
        if !anticlockwise {
            if sweep < 0.0 {
                sweep = sweep.rem_euclid(2.0 * PI);
            } else if sweep >= 2.0 * PI {
                sweep = 2.0 * PI;
            }
        } else if sweep > 0.0 {
            sweep = -(2.0 * PI - sweep.rem_euclid(2.0 * PI));
        } else if sweep <= -2.0 * PI {
            sweep = -2.0 * PI;
        }
        let steps = ((sweep.abs() / (PI / 18.0)).ceil() as usize).clamp(8, 72);
        for s in 0..=steps {
            let a = start_angle + sweep * (s as f32 / steps as f32);
            let pt = self.tx(cx + r * a.cos(), cy + r * a.sin());
            self.current_path.push(pt);
        }
    }

    pub fn ellipse(
        &mut self,
        center: (f32, f32),
        radii: (f32, f32),
        rotation: f32,
        start: f32,
        end: f32,
        anticlockwise: bool,
    ) {
        let (cx, cy) = center;
        let (rx, ry) = radii;
        if rx < 0. || ry < 0.
            || ![cx, cy, rx, ry, rotation, start, end].iter().all(|v| v.is_finite())
        {
            return;
        }
        let tau = 2. * PI;
        let angle = if anticlockwise { start - end } else { end - start };
        let sweep = if angle >= tau { tau } else { angle.rem_euclid(tau) };
        let (sin, cos) = rotation.sin_cos();
        let [a, b, c, d, _, _] = self.state.transform;
        let extent = rx.max(ry) * (a.hypot(b) + c.hypot(d));
        let steps = ((sweep * extent.sqrt()).ceil() as usize).clamp(1, 2048);
        let sign = if anticlockwise { -1. } else { 1. };
        for i in 0..=steps {
            let t = if i == steps && sweep == tau {
                start
            } else {
                start + sign * sweep * (i as f32 / steps as f32)
            };
            let (s, c) = t.sin_cos();
            let (x, y) = (rx * c, ry * s);
            self.current_path.push(self.tx(cx + x * cos - y * sin, cy + x * sin + y * cos));
        }
    }

    fn fill_paths(&self) -> Vec<Path> {
        let mut all = self.subpaths.clone();
        if self.current_path.len() >= 3 {
            all.push((self.current_path.clone(), true));
        }
        all
    }

    pub fn fill(&mut self) {
        self.fill_with_rule(false);
    }

    pub fn fill_with_rule(&mut self, even_odd: bool) {
        let all = self.fill_paths();
        if !all.iter().any(|(pts, _)| pts.len() >= 3) {
            return;
        }
        let paint = self.state.fill_style.clone();
        self.begin_draw();
        self.paint_polygons(&all, &paint, even_odd);
        self.end_draw();
    }

    pub fn stroke(&mut self) {
        let mut all = self.subpaths.clone();
        if self.current_path.len() >= 2 {
            all.push((self.current_path.clone(), false));
        }
        if !all.iter().any(|(pts, _)| pts.len() >= 2) {
            return;
        }
        let paint = self.state.stroke_style.clone();
        self.begin_draw();
        self.stroke_polylines(&all, &paint);
        self.end_draw();
    }

    fn eval_paint(&self, paint: &PaintStyle, px: f32, py: f32) -> [u8; 4] {
        match paint {
            PaintStyle::Solid(c) => *c,
            PaintStyle::LinearGradient {
                x0,
                y0,
                x1,
                y1,
                stops,
            } => {
                let p0 = self.tx(*x0, *y0);
                let p1 = self.tx(*x1, *y1);
                let dx = p1.0 - p0.0;
                let dy = p1.1 - p0.1;
                let len2 = (dx * dx + dy * dy).max(1e-5);
                let t = (((px - p0.0) * dx + (py - p0.1) * dy) / len2).clamp(0.0, 1.0);
                eval_stops(stops, t)
            }
            PaintStyle::RadialGradient {
                x0,
                y0,
                r0,
                x1,
                y1,
                r1,
                stops,
            } => {
                let c = self.tx((*x0 + *x1) * 0.5, (*y0 + *y1) * 0.5);
                let dist = ((px - c.0).powi(2) + (py - c.1).powi(2)).sqrt();
                let span = (r1 - r0).abs().max(1e-4);
                let t = ((dist - r0) / span).clamp(0.0, 1.0);
                eval_stops(stops, t)
            }
        }
    }

    fn blend_surface(&mut self, x: i32, y: i32, col: [u8; 4], cov: f32) {
        if x < 0 || y < 0 || x >= self.surface.width as i32 || y >= self.surface.height as i32 {
            return;
        }
        let clip_cov = self
            .state
            .clip
            .as_ref()
            .map_or(1.0, |clip| clip.coverage(x, y));
        let op = self.state.composite_operation;
        if op.rewrites_uncovered() {
            if clip_cov <= 0.0 {
                return;
            }
            if self.composite_backup.is_none() {
                self.snapshot_and_clear_clip_region();
            }
            let alpha = (col[3] as f32 / 255.0)
                * self.state.global_alpha
                * cov.clamp(0.0, 1.0);
            if alpha <= 0.002 {
                return;
            }
            let Some(old) = self.snapshot_old_pixel(x, y) else {
                return;
            };
            let comp = composite_straight(op, col, alpha, old);
            let idx = ((y as usize) * (self.surface.width as usize) + (x as usize)) * 4;
            if clip_cov >= 0.999 {
                self.surface.data[idx..idx + 4].copy_from_slice(&comp);
                return;
            }
            let old_a = old[3] as f32 / 255.0;
            let comp_a = comp[3] as f32 / 255.0;
            let out_alpha = old_a * (1.0 - clip_cov) + comp_a * clip_cov;
            if out_alpha <= 1e-5 {
                self.surface.data[idx..idx + 4].fill(0);
                return;
            }
            for c in 0..3 {
                let premul = old[c] as f32 * old_a * (1.0 - clip_cov)
                    + comp[c] as f32 * comp_a * clip_cov;
                self.surface.data[idx + c] =
                    (premul / out_alpha).round().clamp(0.0, 255.0) as u8;
            }
            self.surface.data[idx + 3] =
                (out_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
            return;
        }
        let cov = cov * clip_cov;
        let alpha = ((col[3] as f32) / 255.0) * self.state.global_alpha * cov.clamp(0.0, 1.0);
        if alpha <= 0.002 {
            return;
        }
        let idx = ((y as usize) * (self.surface.width as usize) + (x as usize)) * 4;
        if op != CompositeOperation::SourceOver {
            let old: [u8; 4] = self.surface.data[idx..idx + 4].try_into().unwrap();
            let out = composite_straight(op, col, alpha, old);
            self.surface.data[idx..idx + 4].copy_from_slice(&out);
            return;
        }
        let dst_a = self.surface.data[idx + 3] as f32 / 255.0;
        let out_a = alpha + dst_a * (1.0 - alpha);
        if out_a <= 1e-5 {
            return;
        }
        for c in 0..3 {
            let src_v = col[c] as f32;
            let dst_v = self.surface.data[idx + c] as f32;
            let res = (src_v * alpha + dst_v * dst_a * (1.0 - alpha)) / out_a;
            self.surface.data[idx + c] = res.round().clamp(0.0, 255.0) as u8;
        }
        self.surface.data[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
    }

    fn fill_polygons(&mut self, paths: &[Path], paint: &PaintStyle) {
        self.paint_polygons(paths, paint, false);
    }

    fn paint_polygons(&mut self, paths: &[Path], paint: &PaintStyle, even_odd: bool) {
        Self::rasterize_polygons(paths, self.clip_bounds(), even_odd, |px, py, cov| {
            let col = self.eval_paint(paint, px as f32 + 0.5, py as f32 + 0.5);
            self.blend_surface(px, py, col, cov);
        });
    }

    fn rasterize_polygons(
        paths: &[Path],
        [left, top, right, bottom]: [i32; 4],
        even_odd: bool,
        mut draw: impl FnMut(i32, i32, f32),
    ) {
        let mut edges = Vec::new();
        let mut min_x = right as f32;
        let mut max_x = left as f32;
        let mut min_y = bottom as f32;
        let mut max_y = 0.0f32;
        for (pts, _) in paths {
            if pts.len() < 3 {
                continue;
            }
            for i in 0..pts.len() {
                let a = pts[i];
                let b = pts[(i + 1) % pts.len()];
                if (a.1 - b.1).abs() > 1e-5 {
                    min_x = min_x.min(a.0.min(b.0));
                    max_x = max_x.max(a.0.max(b.0));
                    min_y = min_y.min(a.1.min(b.1));
                    max_y = max_y.max(a.1.max(b.1));
                    edges.push((a.0, a.1, b.0, b.1));
                }
            }
        }
        if edges.is_empty() {
            return;
        }

        let x0 = (min_x.floor() as i32).max(left);
        let x1 = (max_x.ceil() as i32).min(right);
        let y0 = (min_y.floor() as i32).max(top);
        let y1 = (max_y.ceil() as i32).min(bottom);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        // A small rectangle should only clear and scan its own columns.
        let mut row_cov = vec![0.0f32; (x1 - x0) as usize];
        let mut crossings = Vec::with_capacity(32);

        for py in y0..y1 {
            row_cov.fill(0.0);
            for sub in 0..4 {
                let sy = py as f32 + (sub as f32 + 0.5) * 0.25;
                crossings.clear();
                for &(ax, ay, bx, by) in &edges {
                    let (ymin, ymax, dir) = if ay < by { (ay, by, 1) } else { (by, ay, -1) };
                    if sy >= ymin && sy < ymax {
                        let t = (sy - ay) / (by - ay);
                        crossings.push((ax + t * (bx - ax), dir));
                    }
                }
                crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
                let mut winding = 0i32;
                let mut span_x0 = 0.0f32;
                for &(cx, dir) in &crossings {
                    if winding == 0 {
                        span_x0 = cx;
                    }
                    if even_odd {
                        winding ^= 1;
                    } else {
                        winding += dir;
                    }
                    if winding == 0 {
                        let sx0 = span_x0.max(x0 as f32);
                        let sx1 = cx.min(x1 as f32);
                        if sx1 > sx0 {
                            let ix0 = sx0.floor() as usize;
                            let ix1 = (sx1.ceil() as usize).min(x1 as usize);
                            for px in ix0..ix1 {
                                let l = sx0.max(px as f32);
                                let r = sx1.min((px + 1) as f32);
                                if r > l {
                                    row_cov[px - x0 as usize] += (r - l) * 0.25;
                                }
                            }
                        }
                    }
                }
            }

            for (px, &cov) in row_cov.iter().enumerate() {
                if cov > 0.004 {
                    draw(px as i32 + x0, py, cov);
                }
            }
        }
    }

    fn stroke_polylines(&mut self, paths: &[Path], paint: &PaintStyle) {
        let scale = ((self.state.transform[0].powi(2) + self.state.transform[1].powi(2)).sqrt())
            .max(0.5);
        let half_w = (self.state.line_width * scale * 0.5).max(0.4);
        let pad = half_w + 1.2;
        let dashes = self.state.line_dash.clone();
        let [left, top, right, bottom] = self.clip_bounds();

        for (pts, closed) in paths {
            if pts.len() < 2 {
                continue;
            }
            let segs = if *closed { pts.len() } else { pts.len() - 1 };
            let mut phase = self.state.line_dash_offset;
            for i in 0..segs {
                let a = pts[i];
                let b = pts[(i + 1) % pts.len()];
                let bx0 = ((a.0.min(b.0) - pad).floor() as i32).max(left);
                let by0 = ((a.1.min(b.1) - pad).floor() as i32).max(top);
                let bx1 = ((a.0.max(b.0) + pad).ceil() as i32).min(right);
                let by1 = ((a.1.max(b.1) + pad).ceil() as i32).min(bottom);

                let abx = b.0 - a.0;
                let aby = b.1 - a.1;
                let len2 = (abx * abx + aby * aby).max(1e-6);
                let dash = if let Some(pattern) = dashes.active() {
                    let Some(segment) = pattern.segment(self.state.transform, abx, aby, &mut phase)
                    else {
                        continue;
                    };
                    Some(segment)
                } else {
                    None
                };

                for py in by0..by1 {
                    let fy = py as f32 + 0.5;
                    for px in bx0..bx1 {
                        let fx = px as f32 + 0.5;
                        let projection = ((fx - a.0) * abx + (fy - a.1) * aby) / len2;
                        let t = projection.clamp(0.0, 1.0);
                        let dx = fx - (a.0 + t * abx);
                        let dy = fy - (a.1 + t * aby);
                        let dist = (dx * dx + dy * dy).sqrt();
                        let mut cov = (half_w + 0.5 - dist).clamp(0.0, 1.0);
                        if cov > 0.004 && let Some(segment) = &dash {
                            cov *= segment.coverage(projection);
                        }
                        if cov > 0.004 {
                            let col = self.eval_paint(paint, fx, fy);
                            self.blend_surface(px, py, col, cov);
                        }
                    }
                }
            }
        }
    }
}

fn composite_straight(
    op: CompositeOperation,
    src: [u8; 4],
    alpha: f32,
    dst: [u8; 4],
) -> [u8; 4] {
    let sa = alpha.clamp(0.0, 1.0);
    let da = dst[3] as f32 / 255.0;
    let (fs, fb) = match op {
        CompositeOperation::SourceOver => (1.0, 1.0 - sa),
        CompositeOperation::SourceIn => (da, 0.0),
        CompositeOperation::SourceOut => (1.0 - da, 0.0),
        CompositeOperation::SourceAtop => (da, 1.0 - sa),
        CompositeOperation::DestinationOver => (1.0 - da, 1.0),
        CompositeOperation::DestinationIn => (0.0, sa),
        CompositeOperation::DestinationOut => (0.0, 1.0 - sa),
        CompositeOperation::DestinationAtop => (1.0 - da, sa),
        CompositeOperation::Lighter => (1.0, 1.0),
        CompositeOperation::Copy => (1.0, 0.0),
        CompositeOperation::Xor => (1.0 - da, 1.0 - sa),
    };
    let mut out_a = sa * fs + da * fb;
    let mut channels = [0.0f32; 3];
    for (i, out) in channels.iter_mut().enumerate() {
        let sc = src[i] as f32 / 255.0 * sa;
        let dc = dst[i] as f32 / 255.0 * da;
        *out = sc * fs + dc * fb;
    }
    if op == CompositeOperation::Lighter {
        out_a = out_a.min(1.0);
        for channel in &mut channels {
            *channel = channel.min(1.0);
        }
    } else {
        out_a = out_a.clamp(0.0, 1.0);
        for channel in &mut channels {
            *channel = channel.clamp(0.0, out_a);
        }
    }
    if out_a <= 1e-5 {
        return [0, 0, 0, 0];
    }
    let inv = 1.0 / out_a;
    [
        (channels[0] * inv * 255.0).round().clamp(0.0, 255.0) as u8,
        (channels[1] * inv * 255.0).round().clamp(0.0, 255.0) as u8,
        (channels[2] * inv * 255.0).round().clamp(0.0, 255.0) as u8,
        (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

fn eval_stops(stops: &[(f32, [u8; 4])], t: f32) -> [u8; 4] {
    if stops.is_empty() {
        return [0, 0, 0, 255];
    }
    if stops.len() == 1 || t <= stops[0].0 {
        return stops[0].1;
    }
    let last = stops[stops.len() - 1];
    if t >= last.0 {
        return last.1;
    }
    for pair in stops.windows(2) {
        let (t0, c0) = pair[0];
        let (t1, c1) = pair[1];
        if t >= t0 && t <= t1 {
            let f = ((t - t0) / (t1 - t0).max(1e-5)).clamp(0.0, 1.0);
            return [
                (c0[0] as f32 * (1.0 - f) + c1[0] as f32 * f).round() as u8,
                (c0[1] as f32 * (1.0 - f) + c1[1] as f32 * f).round() as u8,
                (c0[2] as f32 * (1.0 - f) + c1[2] as f32 * f).round() as u8,
                (c0[3] as f32 * (1.0 - f) + c1[3] as f32 * f).round() as u8,
            ];
        }
    }
    last.1
}
