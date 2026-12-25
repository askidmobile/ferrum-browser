//! Draw positioned glyphs in the canvas coordinate space. A rotation affects
//! the baseline, alignment and glyph outlines, not just the input point.
use super::Canvas2dContext;
use crate::{FontSystem, RasterizedGlyph, text::shape::Run};

struct GlyphMask<'a> {
    glyph: &'a RasterizedGlyph,
    outline: &'a [(i32, i32)],
}

impl GlyphMask<'_> {
    fn pixel(&self, x: i32, y: i32) -> u8 {
        let g = self.glyph;
        if x < 0 || y < 0 || x >= g.width as i32 || y >= g.height as i32 {
            return 0;
        }
        g.bitmap[y as usize * g.width as usize + x as usize]
    }

    fn coverage(&self, x: i32, y: i32) -> f32 {
        if self.outline.is_empty() {
            return f32::from(self.pixel(x, y)) / 255.;
        }
        let mut min = 255;
        let mut max = 0;
        for &(dx, dy) in self.outline {
            let a = self.pixel(x + dx, y + dy);
            min = min.min(a);
            max = max.max(a);
        }
        f32::from(max - min) / 255.
    }

    fn sample(&self, x: f32, y: f32) -> f32 {
        let (ix, iy) = (x.floor() as i32, y.floor() as i32);
        let (fx, fy) = (x - ix as f32, y - iy as f32);
        let top = self.coverage(ix, iy) * (1. - fx) + self.coverage(ix + 1, iy) * fx;
        let bottom = self.coverage(ix, iy + 1) * (1. - fx) + self.coverage(ix + 1, iy + 1) * fx;
        top * (1. - fy) + bottom * fy
    }
}

impl Canvas2dContext {
    pub fn fill_text(&mut self, fonts: &mut FontSystem, text: &str, x: f32, y: f32) {
        self.fill_text_fitted(fonts, text, x, y, None);
    }

    pub fn fill_text_fitted(
        &mut self,
        fonts: &mut FontSystem,
        text: &str,
        x: f32,
        y: f32,
        max_width: Option<f32>,
    ) {
        self.paint_text(fonts, text, x, y, max_width, false);
    }

    pub fn stroke_text(
        &mut self,
        fonts: &mut FontSystem,
        text: &str,
        x: f32,
        y: f32,
        max_width: Option<f32>,
    ) {
        self.paint_text(fonts, text, x, y, max_width, true);
    }

    fn paint_text(
        &mut self,
        fonts: &mut FontSystem,
        text: &str,
        x: f32,
        y: f32,
        max_width: Option<f32>,
        stroke: bool,
    ) {
        if text.is_empty()
            || !x.is_finite()
            || !y.is_finite()
            || max_width.is_some_and(|v| v.is_nan() || v <= 0.)
        {
            return;
        }
        let (ox, oy) = self.tx(x, y);
        let [a, b, c, d, _, _] = self.state.transform;
        if !ox.is_finite() || !oy.is_finite() || a * d == b * c {
            return;
        }
        if self.state.font_size <= 0. || !self.state.font_size.is_finite() {
            return;
        }
        let size = (a.hypot(b).max(c.hypot(d)).max(0.25) * self.state.font_size).min(512.);
        let scale = size / self.state.font_size;
        let family = self.state.font_family.clone();
        let run = Run {
            family: &family,
            size,
            weight: self.state.font_weight,
            italic: self.state.font_italic,
            spacing: 0.,
            features: Default::default(),
            rtl: None,
            visual: false,
        };
        let width = fonts.measure_run_width(text, run);
        if width < 0. || !width.is_finite() {
            return;
        }
        let fit = max_width.map_or(1., |v| (v * scale / width).min(1.));
        let left = match self.state.text_align.as_str() {
            "center" => -width / 2.,
            "end" | "right" => -width,
            _ => 0.,
        };
        let baseline = if self.state.text_baseline == "alphabetic" {
            0.
        } else {
            let (ascent, descent) =
                fonts.font_vertical_metrics(run.family, run.size, run.weight, run.italic);
            let em = run.size / (ascent - descent).max(0.01);
            match self.state.text_baseline {
                "top" => ascent * em,
                "hanging" => ascent * em * 0.8,
                "middle" => (ascent + descent) * em / 2.,
                "ideographic" | "bottom" => descent * em,
                _ => 0.,
            }
        };
        let mut outline = Vec::new();
        let pad = if stroke {
            let r = (self.state.line_width * scale * 0.5).clamp(0.7, 16.);
            let radius = r.ceil() as i32;
            for dy in -radius..=radius {
                for dx in -radius..=radius {
                    if (dx * dx + dy * dy) as f32 <= (r + 0.35).powi(2) {
                        outline.push((dx, dy));
                    }
                }
            }
            radius
        } else {
            0
        };

        // Rasterize at the larger axis scale, then apply the residual affine
        // transform. The common identity and quarter-turn cases use exact
        // integer samples, avoiding blur from sin/cos roundoff.
        let mut axes = [a * fit / scale, b * fit / scale, c / scale, d / scale];
        let nearest = axes.map(f32::round);
        let exact = axes.iter().zip(nearest).all(|(v, n)| (*v - n).abs() < 1e-5)
            && (nearest[0] * nearest[3] - nearest[1] * nearest[2]).abs() == 1.;
        if exact {
            axes = nearest;
        }
        let [a, b, c, d] = axes;
        let det = a * d - b * c;
        if det == 0. || !det.is_finite() {
            return;
        }
        let [clip_l, clip_t, clip_r, clip_b] = self.clip_bounds();
        self.begin_draw();
        fonts.place(text, run, |store, position| {
            if !position.visible {
                return;
            }
            position.with_raster(store, |g| {
                if g.width == 0 || g.height == 0 {
                    return;
                }
                let gx = left + position.x + g.xmin as f32;
                let gy = baseline + position.y + g.ymin as f32;
                let (tx, ty) = if exact {
                    (
                        ox.round() + a * gx.round() + c * gy.round(),
                        oy.round() + b * gx.round() + d * gy.round(),
                    )
                } else {
                    (ox + a * gx + c * gy, oy + b * gx + d * gy)
                };
                let mask = GlyphMask {
                    glyph: g,
                    outline: &outline,
                };
                let mut paint = |sx: i32, sy: i32, coverage: f32| {
                    if coverage > 0.004 {
                        let style = if stroke {
                            &self.state.stroke_style
                        } else {
                            &self.state.fill_style
                        };
                        let col = self.eval_paint(style, sx as f32, sy as f32);
                        self.blend_surface(sx, sy, col, coverage);
                    }
                };
                let w = g.width as i32 + pad;
                let h = g.height as i32 + pad;
                let bounds = |origin: f32, u: f32, v: f32| {
                    let (u0, u1) = (-u * pad as f32, u * w as f32);
                    let (v0, v1) = (-v * pad as f32, v * h as f32);
                    (
                        (origin + u0.min(u1) + v0.min(v1)).floor() as i32,
                        (origin + u0.max(u1) + v0.max(v1)).ceil() as i32,
                    )
                };
                let (x0, x1) = bounds(tx, a, c);
                let (y0, y1) = bounds(ty, b, d);
                for sy in y0.max(clip_t)..y1.min(clip_b) {
                    let dy = sy as f32 + 0.5 - ty;
                    for sx in x0.max(clip_l)..x1.min(clip_r) {
                        let dx = sx as f32 + 0.5 - tx;
                        let u = (d * dx - c * dy) / det - 0.5;
                        let v = (a * dy - b * dx) / det - 0.5;
                        if u < -pad as f32 - 1.
                            || v < -pad as f32 - 1.
                            || u >= w as f32
                            || v >= h as f32
                        {
                            continue;
                        }
                        let coverage = if exact {
                            mask.coverage(u as i32, v as i32)
                        } else {
                            mask.sample(u, v)
                        };
                        paint(sx, sy, coverage);
                    }
                }
            });
        });
        self.end_draw();
    }
}
