//! Fast 2D BGRA32 Framebuffer & SDF Vector Painter (`Painter`).
//!
//! Renders anti-aliased rounded rectangles, borders, soft box-shadows, linear gradients,
//! TrueType glyphs, SVG vector paths, and resampled RGBA images / WebGL surfaces.

use crate::text::FontSystem;
use ferrum_image::svg::parse_svg_path;
use ferrum_image::RgbaImage;
use std::f32::consts::PI;

#[derive(Debug, Clone, Copy)]
pub struct ClipRect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl ClipRect {
    pub fn intersect(self, other: Self) -> Self {
        Self {
            x0: self.x0.max(other.x0),
            y0: self.y0.max(other.y0),
            x1: self.x1.min(other.x1),
            y1: self.y1.min(other.y1),
        }
    }

    #[inline]
    pub fn is_empty(self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }
}

pub struct Painter {
    pub width: u32,
    pub height: u32,
    /// Top-down 32-bit `0xAARRGGBB` (Win32 BGRA in little-endian memory).
    pub pixels: Vec<u32>,
    clip_stack: Vec<ClipRect>,
}

impl Painter {
    pub fn new(width: u32, height: u32) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        Self {
            width: w,
            height: h,
            pixels: vec![0xFF_FF_FF_FF; (w as usize) * (h as usize)],
            clip_stack: vec![ClipRect {
                x0: 0,
                y0: 0,
                x1: w as i32,
                y1: h as i32,
            }],
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        let w = width.max(1);
        let h = height.max(1);
        if self.width != w || self.height != h {
            self.width = w;
            self.height = h;
            self.pixels.resize((w as usize) * (h as usize), 0xFF_FF_FF_FF);
        }
        self.clip_stack.clear();
        self.clip_stack.push(ClipRect {
            x0: 0,
            y0: 0,
            x1: w as i32,
            y1: h as i32,
        });
    }

    #[inline]
    pub fn current_clip(&self) -> ClipRect {
        *self.clip_stack.last().unwrap()
    }

    pub fn push_clip(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let next = ClipRect {
            x0: x.floor() as i32,
            y0: y.floor() as i32,
            x1: (x + w).ceil() as i32,
            y1: (y + h).ceil() as i32,
        };
        let merged = self.current_clip().intersect(next);
        self.clip_stack.push(merged);
    }

    /// Pushes a viewport-level clip intersected only with the root canvas clip,
    /// allowing `position: fixed` subtrees to escape ancestor `overflow: hidden` clips
    /// per CSS Positioned Layout §3.
    pub fn push_viewport_clip(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let next = ClipRect {
            x0: x.floor() as i32,
            y0: y.floor() as i32,
            x1: (x + w).ceil() as i32,
            y1: (y + h).ceil() as i32,
        };
        let root_clip = self.clip_stack[0];
        self.clip_stack.push(root_clip.intersect(next));
    }

    pub fn pop_clip(&mut self) {
        if self.clip_stack.len() > 1 {
            self.clip_stack.pop();
        }
    }

    pub fn clear(&mut self, rgba: [u8; 4]) {
        let packed = pack_bgra(rgba[0], rgba[1], rgba[2], rgba[3]);
        self.pixels.fill(packed);
    }

    #[inline]
    pub fn blend_px(&mut self, x: i32, y: i32, r: u8, g: u8, b: u8, a: u8) {
        if a == 0 {
            return;
        }
        let idx = (y as usize) * (self.width as usize) + (x as usize);
        if a == 255 {
            self.pixels[idx] = pack_bgra(r, g, b, 255);
            return;
        }
        let dst = self.pixels[idx];
        let inv_a = 255 - (a as u32);
        let a32 = a as u32;
        let dr = (dst >> 16) & 0xFF;
        let dg = (dst >> 8) & 0xFF;
        let db = dst & 0xFF;
        let out_r = ((r as u32 * a32 + dr * inv_a + 127) / 255) as u8;
        let out_g = ((g as u32 * a32 + dg * inv_a + 127) / 255) as u8;
        let out_b = ((b as u32 * a32 + db * inv_a + 127) / 255) as u8;
        self.pixels[idx] = pack_bgra(out_r, out_g, out_b, 255);
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, rgba: [u8; 4]) {
        if w <= 0.0 || h <= 0.0 || rgba[3] == 0 {
            return;
        }
        let clip = self.current_clip();
        let x0 = (x.round() as i32).max(clip.x0);
        let y0 = (y.round() as i32).max(clip.y0);
        let x1 = ((x + w).round() as i32).min(clip.x1);
        let y1 = ((y + h).round() as i32).min(clip.y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        let stride = self.width as usize;
        if rgba[3] == 255 {
            let packed = pack_bgra(rgba[0], rgba[1], rgba[2], 255);
            for py in y0..y1 {
                let row = &mut self.pixels
                    [(py as usize) * stride + (x0 as usize)..(py as usize) * stride + (x1 as usize)];
                row.fill(packed);
            }
        } else {
            for py in y0..y1 {
                for px in x0..x1 {
                    self.blend_px(px, py, rgba[0], rgba[1], rgba[2], rgba[3]);
                }
            }
        }
    }

    pub fn fill_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        rgba: [u8; 4],
    ) {
        if w <= 0.0 || h <= 0.0 || rgba[3] == 0 {
            return;
        }
        if radii.iter().all(|&r| r <= 0.25) {
            self.fill_rect(x, y, w, h, rgba);
            return;
        }

        let r = clamp_radii(radii, w, h);
        let clip = self.current_clip();
        let x0 = (x.floor() as i32).max(clip.x0);
        let y0 = (y.floor() as i32).max(clip.y0);
        let x1 = ((x + w).ceil() as i32).min(clip.x1);
        let y1 = ((y + h).ceil() as i32).min(clip.y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let hw = w * 0.5;
        let hh = h * 0.5;

        for py in y0..y1 {
            let fy = py as f32 + 0.5 - cy;
            for px in x0..x1 {
                let fx = px as f32 + 0.5 - cx;
                let dist = sdf_rounded_box(fx, fy, hw, hh, r);
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.002 {
                    let a = ((rgba[3] as f32) * cov).round() as u8;
                    self.blend_px(px, py, rgba[0], rgba[1], rgba[2], a);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn fill_linear_gradient_rounded(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        angle_deg: f32,
        stops: &[(f32, [u8; 4])],
    ) {
        if w <= 0.0 || h <= 0.0 || stops.is_empty() {
            return;
        }
        let r = clamp_radii(radii, w, h);
        let clip = self.current_clip();
        let x0 = (x.floor() as i32).max(clip.x0);
        let y0 = (y.floor() as i32).max(clip.y0);
        let x1 = ((x + w).ceil() as i32).min(clip.x1);
        let y1 = ((y + h).ceil() as i32).min(clip.y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let hw = w * 0.5;
        let hh = h * 0.5;

        // CSS angle: 0deg = up (0, -1), 90deg = right (1, 0), 180deg = down (0, 1)
        let rad = angle_deg * PI / 180.0;
        let dx = rad.sin();
        let dy = -rad.cos();
        let half_len = (dx.abs() * hw + dy.abs() * hh).max(0.5);

        for py in y0..y1 {
            let fy = py as f32 + 0.5 - cy;
            for px in x0..x1 {
                let fx = px as f32 + 0.5 - cx;
                let dist = sdf_rounded_box(fx, fy, hw, hh, r);
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov <= 0.002 {
                    continue;
                }
                let t = (((fx * dx + fy * dy) / half_len) * 0.5 + 0.5).clamp(0.0, 1.0);
                let col = sample_gradient_stops(stops, t);
                let a = ((col[3] as f32) * cov).round() as u8;
                self.blend_px(px, py, col[0], col[1], col[2], a);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_box_shadow(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        offset_x: f32,
        offset_y: f32,
        blur: f32,
        spread: f32,
        rgba: [u8; 4],
    ) {
        if w <= 0.0 || h <= 0.0 || rgba[3] == 0 {
            return;
        }
        let sx = x + offset_x - spread;
        let sy = y + offset_y - spread;
        let sw = (w + spread * 2.0).max(1.0);
        let sh = (h + spread * 2.0).max(1.0);
        let sr = clamp_radii(
            [
                (radii[0] + spread).max(0.0),
                (radii[1] + spread).max(0.0),
                (radii[2] + spread).max(0.0),
                (radii[3] + spread).max(0.0),
            ],
            sw,
            sh,
        );

        let blur_eff = blur.max(0.5);
        let pad = blur_eff * 1.6;
        let clip = self.current_clip();
        let x0 = ((sx - pad).floor() as i32).max(clip.x0);
        let y0 = ((sy - pad).floor() as i32).max(clip.y0);
        let x1 = ((sx + sw + pad).ceil() as i32).min(clip.x1);
        let y1 = ((sy + sh + pad).ceil() as i32).min(clip.y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        let scx = sx + sw * 0.5;
        let scy = sy + sh * 0.5;
        let shw = sw * 0.5;
        let shh = sh * 0.5;

        let ocx = x + w * 0.5;
        let ocy = y + h * 0.5;
        let ohw = w * 0.5;
        let ohh = h * 0.5;
        let orig_r = clamp_radii(radii, w, h);

        for py in y0..y1 {
            let py_f = py as f32 + 0.5;
            for px in x0..x1 {
                let px_f = px as f32 + 0.5;
                // Mask out interior of original box so translucent boxes don't darken themselves
                let inner_d = sdf_rounded_box(px_f - ocx, py_f - ocy, ohw, ohh, orig_r);
                if inner_d < -0.5 {
                    continue;
                }
                let sd = sdf_rounded_box(px_f - scx, py_f - scy, shw, shh, sr);
                // Smooth Gaussian-like falloff over `[-blur_eff * 0.5 .. blur_eff * 1.4]`
                let u = ((blur_eff * 1.2 - sd) / (blur_eff * 1.7)).clamp(0.0, 1.0);
                let falloff = u * u * (3.0 - 2.0 * u);
                if falloff > 0.004 {
                    let a = ((rgba[3] as f32) * falloff).round() as u8;
                    self.blend_px(px, py, rgba[0], rgba[1], rgba[2], a);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded_border(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        widths: [f32; 4], // [top, right, bottom, left]
        colors: [[u8; 4]; 4],
    ) {
        if w <= 0.0
            || h <= 0.0
            || widths.iter().all(|&bw| bw <= 0.05)
            || widths
                .iter()
                .zip(colors.iter())
                .all(|(&bw, c)| bw <= 0.05 || c[3] == 0)
        {
            return;
        }

        let uniform_w = (widths[0] - widths[1]).abs() < 0.05
            && (widths[0] - widths[2]).abs() < 0.05
            && (widths[0] - widths[3]).abs() < 0.05;
        let uniform_c = colors[0] == colors[1] && colors[0] == colors[2] && colors[0] == colors[3];

        if radii.iter().all(|&r| r <= 0.25) && (!uniform_w || !uniform_c) {
            // Sharp CSS2.1 mitered borders (supports CSS triangles/diamonds & multi-color borders)
            let [bt, br, bb, bl] = widths;
            let clip = self.current_clip();
            let x0 = (x.floor() as i32).max(clip.x0);
            let y0 = (y.floor() as i32).max(clip.y0);
            let x1 = ((x + w).ceil() as i32).min(clip.x1);
            let y1 = ((y + h).ceil() as i32).min(clip.y1);
            if x1 <= x0 || y1 <= y0 {
                return;
            }
            for py in y0..y1 {
                let ty = py as f32 + 0.5 - y;
                let by = (y + h) - (py as f32 + 0.5);
                let in_top = bt > 0.05 && ty < bt;
                let in_bot = bb > 0.05 && by < bb;
                for px in x0..x1 {
                    let lx = px as f32 + 0.5 - x;
                    let rx = (x + w) - (px as f32 + 0.5);
                    let in_left = bl > 0.05 && lx < bl;
                    let in_right = br > 0.05 && rx < br;
                    if !in_top && !in_bot && !in_left && !in_right {
                        continue;
                    }
                    let col = if in_top
                        && (!in_left || ty * bl <= lx * bt)
                        && (!in_right || ty * br <= rx * bt)
                    {
                        colors[0]
                    } else if in_bot
                        && (!in_left || by * bl <= lx * bb)
                        && (!in_right || by * br <= rx * bb)
                    {
                        colors[2]
                    } else if in_left
                        && (!in_top || lx * bt < ty * bl)
                        && (!in_bot || lx * bb < by * bl)
                    {
                        colors[3]
                    } else if in_right {
                        colors[1]
                    } else {
                        continue;
                    };
                    if col[3] > 0 {
                        self.blend_px(px, py, col[0], col[1], col[2], col[3]);
                    }
                }
            }
            return;
        }

        let r = clamp_radii(radii, w, h);
        let clip = self.current_clip();
        let x0 = (x.floor() as i32).max(clip.x0);
        let y0 = (y.floor() as i32).max(clip.y0);
        let x1 = ((x + w).ceil() as i32).min(clip.x1);
        let y1 = ((y + h).ceil() as i32).min(clip.y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let hw = w * 0.5;
        let hh = h * 0.5;

        let ix = x + widths[3];
        let iy = y + widths[0];
        let iw = (w - widths[3] - widths[1]).max(0.0);
        let ih = (h - widths[0] - widths[2]).max(0.0);
        let icx = ix + iw * 0.5;
        let icy = iy + ih * 0.5;
        let ihw = iw * 0.5;
        let ihh = ih * 0.5;
        let ir = clamp_radii(
            [
                (r[0] - widths[0].max(widths[3])).max(0.0),
                (r[1] - widths[0].max(widths[1])).max(0.0),
                (r[2] - widths[2].max(widths[1])).max(0.0),
                (r[3] - widths[2].max(widths[3])).max(0.0),
            ],
            iw.max(0.01),
            ih.max(0.01),
        );

        for py in y0..y1 {
            let py_f = py as f32 + 0.5;
            for px in x0..x1 {
                let px_f = px as f32 + 0.5;
                let d_out = sdf_rounded_box(px_f - cx, py_f - cy, hw, hh, r);
                if d_out >= 0.5 {
                    continue;
                }
                let d_in = sdf_rounded_box(px_f - icx, py_f - icy, ihw, ihh, ir);
                if d_in <= -0.5 {
                    continue;
                }
                let cov_out = (0.5 - d_out).clamp(0.0, 1.0);
                let cov_in = (0.5 + d_in).clamp(0.0, 1.0);
                let cov = cov_out * cov_in;
                if cov <= 0.002 {
                    continue;
                }

                let col = if uniform_c {
                    colors[0]
                } else {
                    // Pick color ONLY among sides that actually have a non-zero border width!
                    let [bt, br, bb, bl] = widths;
                    let mut best_ratio = f32::INFINITY;
                    let mut chosen = [0u8; 4];
                    if bt > 0.05 {
                        let r = (py_f - y) / bt;
                        if r < best_ratio {
                            best_ratio = r;
                            chosen = colors[0];
                        }
                    }
                    if br > 0.05 {
                        let r = ((x + w) - px_f) / br;
                        if r < best_ratio {
                            best_ratio = r;
                            chosen = colors[1];
                        }
                    }
                    if bb > 0.05 {
                        let r = ((y + h) - py_f) / bb;
                        if r < best_ratio {
                            best_ratio = r;
                            chosen = colors[2];
                        }
                    }
                    if bl > 0.05 {
                        let r = (px_f - x) / bl;
                        if r < best_ratio {
                            chosen = colors[3];
                        }
                    }
                    chosen
                };
                let a = ((col[3] as f32) * cov).round() as u8;
                self.blend_px(px, py, col[0], col[1], col[2], a);
            }
        }
    }

    pub fn draw_line(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        thickness: f32,
        rgba: [u8; 4],
    ) {
        if rgba[3] == 0 || thickness <= 0.0 {
            return;
        }
        let half = thickness * 0.5;
        let pad = half + 1.0;
        let clip = self.current_clip();
        let bx0 = ((x0.min(x1) - pad).floor() as i32).max(clip.x0);
        let by0 = ((y0.min(y1) - pad).floor() as i32).max(clip.y0);
        let bx1 = ((x0.max(x1) + pad).ceil() as i32).min(clip.x1);
        let by1 = ((y0.max(y1) + pad).ceil() as i32).min(clip.y1);

        let abx = x1 - x0;
        let aby = y1 - y0;
        let len2 = (abx * abx + aby * aby).max(1e-6);

        for py in by0..by1 {
            let fy = py as f32 + 0.5;
            for px in bx0..bx1 {
                let fx = px as f32 + 0.5;
                let t = (((fx - x0) * abx + (fy - y0) * aby) / len2).clamp(0.0, 1.0);
                let dx = fx - (x0 + t * abx);
                let dy = fy - (y0 + t * aby);
                let dist = (dx * dx + dy * dy).sqrt();
                let cov = (half + 0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.004 {
                    let a = ((rgba[3] as f32) * cov).round() as u8;
                    self.blend_px(px, py, rgba[0], rgba[1], rgba[2], a);
                }
            }
        }
    }

    pub fn stroke_svg_icon(
        &mut self,
        path_d: &str,
        x: f32,
        y: f32,
        size: f32,
        viewbox_size: f32,
        thickness: f32,
        rgba: [u8; 4],
    ) {
        let scale = size / viewbox_size.max(1.0);
        for (pts, closed) in parse_svg_path(path_d) {
            if pts.len() < 2 {
                continue;
            }
            let segs = if closed { pts.len() } else { pts.len() - 1 };
            for i in 0..segs {
                let p0 = pts[i];
                let p1 = pts[(i + 1) % pts.len()];
                self.draw_line(
                    x + p0.0 * scale,
                    y + p0.1 * scale,
                    x + p1.0 * scale,
                    y + p1.1 * scale,
                    thickness,
                    rgba,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_rgba_buffer(
        &mut self,
        x: f32,
        y: f32,
        dst_w: f32,
        dst_h: f32,
        radii: [f32; 4],
        src_rgba: &[u8],
        src_w: u32,
        src_h: u32,
        opacity: f32,
    ) {
        if dst_w <= 0.5 || dst_h <= 0.5 || src_w == 0 || src_h == 0 || opacity <= 0.001 {
            return;
        }
        if src_rgba.len() < (src_w as usize) * (src_h as usize) * 4 {
            return;
        }

        let clip = self.current_clip();
        let x0 = (x.floor() as i32).max(clip.x0);
        let y0 = (y.floor() as i32).max(clip.y0);
        let x1 = ((x + dst_w).ceil() as i32).min(clip.x1);
        let y1 = ((y + dst_h).ceil() as i32).min(clip.y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        let has_radius = radii.iter().any(|&r| r > 0.25);
        let r = clamp_radii(radii, dst_w, dst_h);
        let cx = x + dst_w * 0.5;
        let cy = y + dst_h * 0.5;
        let hw = dst_w * 0.5;
        let hh = dst_h * 0.5;

        let exact_1to1 = !has_radius
            && opacity >= 0.999
            && (dst_w - src_w as f32).abs() < 0.05
            && (dst_h - src_h as f32).abs() < 0.05
            && (x - x.round()).abs() < 0.05
            && (y - y.round()).abs() < 0.05;

        if exact_1to1 {
            let ix = x.round() as i32;
            let iy = y.round() as i32;
            for py in y0..y1 {
                let sy = (py - iy).clamp(0, src_h as i32 - 1) as usize;
                for px in x0..x1 {
                    let sx = (px - ix).clamp(0, src_w as i32 - 1) as usize;
                    let si = (sy * (src_w as usize) + sx) * 4;
                    self.blend_px(
                        px,
                        py,
                        src_rgba[si],
                        src_rgba[si + 1],
                        src_rgba[si + 2],
                        src_rgba[si + 3],
                    );
                }
            }
            return;
        }

        for py in y0..y1 {
            let py_f = py as f32 + 0.5;
            let v = ((py_f - y) / dst_h).clamp(0.0, 1.0);
            let fy = (v * (src_h as f32) - 0.5).clamp(0.0, (src_h - 1) as f32);
            let sy0 = fy.floor() as usize;
            let sy1 = (sy0 + 1).min(src_h as usize - 1);
            let ty = fy - sy0 as f32;

            for px in x0..x1 {
                let px_f = px as f32 + 0.5;
                let mut cov = opacity;
                if has_radius {
                    let d = sdf_rounded_box(px_f - cx, py_f - cy, hw, hh, r);
                    let rcov = (0.5 - d).clamp(0.0, 1.0);
                    if rcov <= 0.002 {
                        continue;
                    }
                    cov *= rcov;
                }

                let u = ((px_f - x) / dst_w).clamp(0.0, 1.0);
                let fx = (u * (src_w as f32) - 0.5).clamp(0.0, (src_w - 1) as f32);
                let sx0 = fx.floor() as usize;
                let sx1 = (sx0 + 1).min(src_w as usize - 1);
                let tx = fx - sx0 as f32;

                let i00 = (sy0 * (src_w as usize) + sx0) * 4;
                let i10 = (sy0 * (src_w as usize) + sx1) * 4;
                let i01 = (sy1 * (src_w as usize) + sx0) * 4;
                let i11 = (sy1 * (src_w as usize) + sx1) * 4;

                let mut c = [0u8; 4];
                for k in 0..4 {
                    let top = src_rgba[i00 + k] as f32 * (1.0 - tx) + src_rgba[i10 + k] as f32 * tx;
                    let bot = src_rgba[i01 + k] as f32 * (1.0 - tx) + src_rgba[i11 + k] as f32 * tx;
                    c[k] = (top * (1.0 - ty) + bot * ty).round() as u8;
                }
                let a = ((c[3] as f32) * cov).round() as u8;
                self.blend_px(px, py, c[0], c[1], c[2], a);
            }
        }
    }

    pub fn draw_image(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        img: &RgbaImage,
        opacity: f32,
    ) {
        self.draw_rgba_buffer(
            x,
            y,
            w,
            h,
            radii,
            &img.data,
            img.width,
            img.height,
            opacity,
        );
    }

    /// Paints a solid `tint_rgba` color masked by the alpha channel of `mask_img`
    /// (CSS `mask-image` / `-webkit-mask-image` monochrome SVG icons).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_masked_image(
        &mut self,
        x: f32,
        y: f32,
        dst_w: f32,
        dst_h: f32,
        mask_img: &RgbaImage,
        tint_rgba: [u8; 4],
    ) {
        if dst_w <= 0.5 || dst_h <= 0.5 || mask_img.width == 0 || mask_img.height == 0 || tint_rgba[3] == 0 {
            return;
        }
        let clip = self.current_clip();
        let x0 = (x.floor() as i32).max(clip.x0);
        let y0 = (y.floor() as i32).max(clip.y0);
        let x1 = ((x + dst_w).ceil() as i32).min(clip.x1);
        let y1 = ((y + dst_h).ceil() as i32).min(clip.y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let sw = mask_img.width as usize;
        let sh = mask_img.height as usize;
        for py in y0..y1 {
            let v = (((py as f32 + 0.5) - y) / dst_h).clamp(0.0, 1.0);
            let fy = (v * (sh as f32) - 0.5).clamp(0.0, (sh - 1) as f32);
            let sy0 = fy.floor() as usize;
            let sy1 = (sy0 + 1).min(sh - 1);
            let ty = fy - sy0 as f32;
            for px in x0..x1 {
                let u = (((px as f32 + 0.5) - x) / dst_w).clamp(0.0, 1.0);
                let fx = (u * (sw as f32) - 0.5).clamp(0.0, (sw - 1) as f32);
                let sx0 = fx.floor() as usize;
                let sx1 = (sx0 + 1).min(sw - 1);
                let tx = fx - sx0 as f32;

                let a00 = mask_img.data[(sy0 * sw + sx0) * 4 + 3] as f32;
                let a10 = mask_img.data[(sy0 * sw + sx1) * 4 + 3] as f32;
                let a01 = mask_img.data[(sy1 * sw + sx0) * 4 + 3] as f32;
                let a11 = mask_img.data[(sy1 * sw + sx1) * 4 + 3] as f32;
                let top = a00 + (a10 - a00) * tx;
                let bot = a01 + (a11 - a01) * tx;
                let mask_a = (top + (bot - top) * ty) / 255.0;
                let final_a = ((tint_rgba[3] as f32) * mask_a).round() as u8;
                if final_a > 0 {
                    self.blend_px(px, py, tint_rgba[0], tint_rgba[1], tint_rgba[2], final_a);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        fonts: &mut FontSystem,
        x: f32,
        baseline_y: f32,
        text: &str,
        family: &str,
        size_px: f32,
        weight: u16,
        italic: bool,
        letter_spacing: f32,
        rgba: [u8; 4],
    ) -> f32 {
        if rgba[3] == 0 || text.is_empty() || size_px <= 0.1 {
            return 0.0;
        }
        let clip = self.current_clip();
        if clip.is_empty() {
            return 0.0;
        }

        let mut pen_x = x;
        let base_y_i = baseline_y.round() as i32;

        for ch in text.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            if ch == '\t' {
                let sp = fonts.get_glyph(' ', family, size_px, weight, italic);
                pen_x += sp.advance_width * 4.0 + letter_spacing;
                continue;
            }
            let g = fonts.get_glyph(ch, family, size_px, weight, italic);
            if g.width > 0 && g.height > 0 {
                let gx0 = pen_x.round() as i32 + g.xmin;
                let gy0 = base_y_i + g.ymin;
                let gx1 = gx0 + g.width as i32;
                let gy1 = gy0 + g.height as i32;

                let cx0 = gx0.max(clip.x0);
                let cy0 = gy0.max(clip.y0);
                let cx1 = gx1.min(clip.x1);
                let cy1 = gy1.min(clip.y1);

                if cx1 > cx0 && cy1 > cy0 {
                    let gw = g.width as usize;
                    for py in cy0..cy1 {
                        let sy = (py - gy0) as usize;
                        for px in cx0..cx1 {
                            let sx = (px - gx0) as usize;
                            let cov = g.bitmap[sy * gw + sx];
                            if cov > 0 {
                                let a = (((rgba[3] as u32) * (cov as u32) + 127) / 255) as u8;
                                self.blend_px(px, py, rgba[0], rgba[1], rgba[2], a);
                            }
                        }
                    }
                }
            }
            pen_x += g.advance_width + letter_spacing;
        }
        pen_x - x
    }
}

#[inline]
pub fn pack_bgra(r: u8, g: u8, b: u8, a: u8) -> u32 {
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

fn clamp_radii(mut r: [f32; 4], w: f32, h: f32) -> [f32; 4] {
    let max_r = (w.min(h) * 0.5).max(0.0);
    for v in &mut r {
        *v = v.clamp(0.0, max_r);
    }
    r
}

/// Exact SDF of a rounded box centered at `(0, 0)` with half-extents `(hw, hh)`
/// and corner radii `[tl, tr, br, bl]`.
#[inline]
fn sdf_rounded_box(px: f32, py: f32, hw: f32, hh: f32, r: [f32; 4]) -> f32 {
    let radius = if px >= 0.0 {
        if py < 0.0 { r[1] } else { r[2] }
    } else if py < 0.0 {
        r[0]
    } else {
        r[3]
    };
    let qx = px.abs() - hw + radius;
    let qy = py.abs() - hh + radius;
    let out_x = qx.max(0.0);
    let out_y = qy.max(0.0);
    (out_x * out_x + out_y * out_y).sqrt() + qx.max(qy).min(0.0) - radius
}

fn sample_gradient_stops(stops: &[(f32, [u8; 4])], t: f32) -> [u8; 4] {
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
            let span = (t1 - t0).max(1e-5);
            let f = ((t - t0) / span).clamp(0.0, 1.0);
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
