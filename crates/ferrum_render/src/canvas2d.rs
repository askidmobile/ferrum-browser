//! Scratch-built HTML5 `<canvas>` 2D Rendering Context (`Canvas2dContext`).
//!
//! Supports full 2D affine transform stack (`save`/`restore`/`translate`/`rotate`/`scale`),
//! vector subpaths (`beginPath`, `moveTo`, `lineTo`, `arc`, `quadraticCurveTo`, `bezierCurveTo`,
//! `rect`, `closePath`, `fill`, `stroke`), linear/radial gradients, text rendering, and
//! `getImageData` / `putImageData` / `drawImage` / `toDataURL`.

mod bitmap;

use crate::text::FontSystem;
use ferrum_image::RgbaImage;
use std::f32::consts::PI;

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

#[derive(Debug, Clone)]
pub struct CanvasState {
    pub transform: [f32; 6],
    pub fill_style: PaintStyle,
    pub stroke_style: PaintStyle,
    pub line_width: f32,
    pub global_alpha: f32,
    pub image_smoothing: bool,
    pub font_family: String,
    pub font_size: f32,
    pub font_weight: u16,
    pub font_italic: bool,
    pub text_align: String,
}

impl Default for CanvasState {
    fn default() -> Self {
        Self {
            transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            fill_style: PaintStyle::Solid([0, 0, 0, 255]),
            stroke_style: PaintStyle::Solid([0, 0, 0, 255]),
            line_width: 1.0,
            global_alpha: 1.0,
            image_smoothing: true,
            font_family: String::from("Segoe UI"),
            font_size: 14.0,
            font_weight: 400,
            font_italic: false,
            text_align: String::from("start"),
        }
    }
}

pub struct Canvas2dContext {
    pub surface: RgbaImage,
    pub state: CanvasState,
    pub state_stack: Vec<CanvasState>,
    pub subpaths: Vec<(Vec<(f32, f32)>, bool)>,
    pub current_path: Vec<(f32, f32)>,
}

impl Canvas2dContext {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            surface: RgbaImage::new(width, height),
            state: CanvasState::default(),
            state_stack: Vec::new(),
            subpaths: Vec::new(),
            current_path: Vec::new(),
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        self.surface = RgbaImage::new(width, height);
        self.state = CanvasState::default();
        self.state_stack.clear();
        self.subpaths.clear();
        self.current_path.clear();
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
        let x0 = p0.0.min(p1.0).floor().max(0.0) as u32;
        let y0 = p0.1.min(p1.1).floor().max(0.0) as u32;
        let x1 = (p0.0.max(p1.0).ceil() as u32).min(self.surface.width);
        let y1 = (p0.1.max(p1.1).ceil() as u32).min(self.surface.height);
        for py in y0..y1 {
            for px in x0..x1 {
                self.surface.set_pixel(px, py, [0, 0, 0, 0]);
            }
        }
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let poly = vec![
            self.tx(x, y),
            self.tx(x + w, y),
            self.tx(x + w, y + h),
            self.tx(x, y + h),
        ];
        let paint = self.state.fill_style.clone();
        self.fill_polygons(&[(poly, true)], &paint);
    }

    pub fn stroke_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let poly = vec![
            self.tx(x, y),
            self.tx(x + w, y),
            self.tx(x + w, y + h),
            self.tx(x, y + h),
        ];
        let paint = self.state.stroke_style.clone();
        self.stroke_polylines(&[(poly, true)], &paint);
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

    pub fn fill(&mut self) {
        let mut all = self.subpaths.clone();
        if self.current_path.len() >= 3 {
            all.push((self.current_path.clone(), true));
        }
        let paint = self.state.fill_style.clone();
        self.fill_polygons(&all, &paint);
    }

    pub fn stroke(&mut self) {
        let mut all = self.subpaths.clone();
        if self.current_path.len() >= 2 {
            all.push((self.current_path.clone(), false));
        }
        let paint = self.state.stroke_style.clone();
        self.stroke_polylines(&all, &paint);
    }

    pub fn fill_text(&mut self, fonts: &mut FontSystem, text: &str, x: f32, y: f32) {
        let (mut px, py) = self.tx(x, y);
        let scale = ((self.state.transform[0].powi(2) + self.state.transform[1].powi(2)).sqrt())
            .max(0.25);
        let size_px = self.state.font_size * scale;

        if self.state.text_align == "center" || self.state.text_align == "right" || self.state.text_align == "end" {
            let w = fonts.measure_text(
                text,
                &self.state.font_family,
                size_px,
                self.state.font_weight,
                self.state.font_italic,
                0.0,
            );
            if self.state.text_align == "center" {
                px -= w * 0.5;
            } else {
                px -= w;
            }
        }

        let base_y = py.round() as i32;
        for ch in text.chars() {
            let g = fonts.get_glyph(
                ch,
                &self.state.font_family,
                size_px,
                self.state.font_weight,
                self.state.font_italic,
            );
            if g.width > 0 && g.height > 0 {
                let gx0 = px.round() as i32 + g.xmin;
                let gy0 = base_y + g.ymin;
                for dy in 0..(g.height as i32) {
                    let sy = gy0 + dy;
                    if sy < 0 || sy >= self.surface.height as i32 {
                        continue;
                    }
                    for dx in 0..(g.width as i32) {
                        let sx = gx0 + dx;
                        if sx < 0 || sx >= self.surface.width as i32 {
                            continue;
                        }
                        let cov = g.bitmap[(dy as usize) * (g.width as usize) + (dx as usize)];
                        if cov > 0 {
                            let col = self.eval_paint(&self.state.fill_style, sx as f32, sy as f32);
                            self.blend_surface(sx, sy, col, (cov as f32) / 255.0);
                        }
                    }
                }
            }
            px += g.advance_width;
        }
    }

    pub fn stroke_text(
        &mut self,
        fonts: &mut FontSystem,
        text: &str,
        x: f32,
        y: f32,
        max_width: Option<f32>,
    ) {
        if text.is_empty() || !x.is_finite() || !y.is_finite() {
            return;
        }
        let bounded_max = match max_width {
            Some(mw) if mw.is_nan() || mw <= 0.0 => return,
            Some(mw) if mw.is_finite() => Some(mw),
            _ => None,
        };
        let (mut px, py) = self.tx(x, y);
        let scale = ((self.state.transform[0].powi(2) + self.state.transform[1].powi(2)).sqrt())
            .max(0.25);
        let size_px = self.state.font_size * scale;
        let nat_w = fonts.measure_text(
            text,
            &self.state.font_family,
            size_px,
            self.state.font_weight,
            self.state.font_italic,
            0.0,
        );
        let x_scale = match bounded_max {
            Some(mw) => {
                let max_px = mw * scale;
                if nat_w > max_px && nat_w > 0.0 {
                    (max_px / nat_w).clamp(0.05, 1.0)
                } else {
                    1.0
                }
            }
            None => 1.0,
        };
        let draw_w = nat_w * x_scale;
        if self.state.text_align == "center" {
            px -= draw_w * 0.5;
        } else if self.state.text_align == "right" || self.state.text_align == "end" {
            px -= draw_w;
        }

        let r = (self.state.line_width * scale * 0.5).clamp(0.5, 16.0);
        let eff_r = r.max(0.7);
        let ir = eff_r.ceil() as i32;
        let r2 = (eff_r + 0.35).powi(2);
        let mut offsets = Vec::new();
        for oy in -ir..=ir {
            for ox in -ir..=ir {
                if ((ox * ox + oy * oy) as f32) <= r2 {
                    offsets.push((ox, oy));
                }
            }
        }

        let base_y = py.round() as i32;
        let surf_w = self.surface.width as i32;
        let surf_h = self.surface.height as i32;
        for ch in text.chars() {
            let g = fonts.get_glyph(
                ch,
                &self.state.font_family,
                size_px,
                self.state.font_weight,
                self.state.font_italic,
            );
            if g.width > 0 && g.height > 0 {
                let gw = ((g.width as f32) * x_scale).round().max(1.0) as i32;
                let gh = g.height as i32;
                let gx0 = px.round() as i32 + ((g.xmin as f32) * x_scale).round() as i32;
                let gy0 = base_y + g.ymin;
                let src_w = g.width as usize;
                let sample = |lx: i32, ly: i32| -> f32 {
                    if lx < 0 || ly < 0 || lx >= gw || ly >= gh {
                        return 0.0;
                    }
                    let sx_g = if x_scale < 0.999 {
                        (((lx as f32 + 0.5) / x_scale) as usize).min(src_w - 1)
                    } else {
                        lx as usize
                    };
                    g.bitmap[(ly as usize) * src_w + sx_g] as f32 / 255.0
                };
                for ly in -ir..(gh + ir) {
                    let sy = gy0 + ly;
                    if sy < 0 || sy >= surf_h {
                        continue;
                    }
                    for lx in -ir..(gw + ir) {
                        let sx = gx0 + lx;
                        if sx < 0 || sx >= surf_w {
                            continue;
                        }
                        let mut max_a = 0.0f32;
                        let mut min_a = 1.0f32;
                        for &(ox, oy) in &offsets {
                            let a = sample(lx + ox, ly + oy);
                            if a > max_a {
                                max_a = a;
                            }
                            if a < min_a {
                                min_a = a;
                            }
                        }
                        let contour = (max_a - min_a).clamp(0.0, 1.0);
                        if contour > 0.004 {
                            let col =
                                self.eval_paint(&self.state.stroke_style, sx as f32, sy as f32);
                            self.blend_surface(sx, sy, col, contour);
                        }
                    }
                }
            }
            px += g.advance_width * x_scale;
        }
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
        let alpha = ((col[3] as f32) / 255.0) * self.state.global_alpha * cov.clamp(0.0, 1.0);
        if alpha <= 0.002 {
            return;
        }
        let idx = ((y as usize) * (self.surface.width as usize) + (x as usize)) * 4;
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

    fn fill_polygons(&mut self, paths: &[(Vec<(f32, f32)>, bool)], paint: &PaintStyle) {
        let mut edges = Vec::new();
        let mut min_y = self.surface.height as f32;
        let mut max_y = 0.0f32;
        for (pts, _) in paths {
            if pts.len() < 3 {
                continue;
            }
            for i in 0..pts.len() {
                let a = pts[i];
                let b = pts[(i + 1) % pts.len()];
                if (a.1 - b.1).abs() > 1e-5 {
                    min_y = min_y.min(a.1.min(b.1));
                    max_y = max_y.max(a.1.max(b.1));
                    edges.push((a.0, a.1, b.0, b.1));
                }
            }
        }
        if edges.is_empty() {
            return;
        }

        let y0 = (min_y.floor() as i32).max(0);
        let y1 = (max_y.ceil() as i32).min(self.surface.height as i32);
        let w = self.surface.width as usize;
        let mut row_cov = vec![0.0f32; w];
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
                    winding += dir;
                    if winding == 0 {
                        let sx0 = span_x0.max(0.0);
                        let sx1 = cx.min(w as f32);
                        if sx1 > sx0 {
                            let ix0 = sx0.floor() as usize;
                            let ix1 = (sx1.ceil() as usize).min(w);
                            for px in ix0..ix1 {
                                let l = sx0.max(px as f32);
                                let r = sx1.min((px + 1) as f32);
                                if r > l {
                                    row_cov[px] += (r - l) * 0.25;
                                }
                            }
                        }
                    }
                }
            }

            for (px, &cov) in row_cov.iter().enumerate() {
                if cov > 0.004 {
                    let col = self.eval_paint(paint, px as f32 + 0.5, py as f32 + 0.5);
                    self.blend_surface(px as i32, py, col, cov);
                }
            }
        }
    }

    fn stroke_polylines(&mut self, paths: &[(Vec<(f32, f32)>, bool)], paint: &PaintStyle) {
        let scale = ((self.state.transform[0].powi(2) + self.state.transform[1].powi(2)).sqrt())
            .max(0.5);
        let half_w = (self.state.line_width * scale * 0.5).max(0.4);
        let pad = half_w + 1.2;

        for (pts, closed) in paths {
            if pts.len() < 2 {
                continue;
            }
            let segs = if *closed { pts.len() } else { pts.len() - 1 };
            for i in 0..segs {
                let a = pts[i];
                let b = pts[(i + 1) % pts.len()];
                let bx0 = ((a.0.min(b.0) - pad).floor() as i32).max(0);
                let by0 = ((a.1.min(b.1) - pad).floor() as i32).max(0);
                let bx1 = ((a.0.max(b.0) + pad).ceil() as i32).min(self.surface.width as i32);
                let by1 = ((a.1.max(b.1) + pad).ceil() as i32).min(self.surface.height as i32);

                let abx = b.0 - a.0;
                let aby = b.1 - a.1;
                let len2 = (abx * abx + aby * aby).max(1e-6);

                for py in by0..by1 {
                    let fy = py as f32 + 0.5;
                    for px in bx0..bx1 {
                        let fx = px as f32 + 0.5;
                        let t = (((fx - a.0) * abx + (fy - a.1) * aby) / len2).clamp(0.0, 1.0);
                        let dx = fx - (a.0 + t * abx);
                        let dy = fy - (a.1 + t * aby);
                        let dist = (dx * dx + dy * dy).sqrt();
                        let cov = (half_w + 0.5 - dist).clamp(0.0, 1.0);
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
