//! Off-screen compositing. Filter inputs are transparent outside the image.
use super::*;

impl Scene {
    pub(super) fn blur_sigma(
        &self,
        e: &Element,
        state: &SvgStyle,
        b: &mut Budget,
    ) -> Option<(f32, f32)> {
        let id = self.fragment(e, "filter", "filter")?;
        for child in self.children(id) {
            if !b.spend(1) {
                return None;
            }
            let filter = &self.nodes[child];
            if filter.name != "fegaussianblur" {
                continue;
            }
            if !b.spend(filter.cost) {
                return None;
            }
            let sigma = parse_numbers(filter.attr("stdDeviation")?);
            let x = *sigma.first()?;
            let y = sigma.get(1).copied().unwrap_or(x);
            if x < 0. || y < 0. || x + y == 0. {
                return None;
            }
            let [a, m, c, d, ..] = state.transform.m;
            return Some(((a * x).hypot(c * y).min(16.), (m * x).hypot(d * y).min(16.)));
        }
        None
    }
}

pub(super) fn composite(dst: &mut RgbaImage, layer: &RgbaImage, alpha: f32) {
    let width = dst.width as usize;
    for (i, p) in layer.data.chunks_exact(4).enumerate() {
        if p[3] != 0 {
            blend_pixel(
                dst,
                (i % width) as i32,
                (i / width) as i32,
                [p[0], p[1], p[2], p[3]],
                alpha,
            );
        }
    }
}

pub(super) fn mask(layer: &mut RgbaImage, mat: &RgbaImage, luminance: bool) {
    for (out, p) in layer.data.chunks_exact_mut(4).zip(mat.data.chunks_exact(4)) {
        let fraction = if luminance {
            (0.2125 * p[0] as f32 + 0.7154 * p[1] as f32 + 0.0721 * p[2] as f32) / 255.
        } else {
            1.
        };
        out[3] = (out[3] as f32 * p[3] as f32 * (fraction / 255.)).round() as u8;
        if out[3] == 0 {
            out.fill(0);
        }
    }
}

// Separable Gaussian. Accumulate premultiplied color so transparent pixels
// cannot produce a dark fringe, then convert back to the straight RGBA buffer.
pub(super) fn blur(layer: &mut RgbaImage, (sx, sy): (f32, f32), b: &mut Budget) {
    let w = layer.width as i32;
    let h = layer.height as i32;
    let radius = |s: f32| if s <= 0.05 { 0 } else { (3. * s).ceil() as i32 };
    let rx = radius(sx);
    let ry = radius(sy);
    if rx + ry == 0 || !b.spend(w as usize * h as usize * (2 * (rx + ry) + 2) as usize) {
        return;
    }
    let mut scratch = vec![0u8; layer.data.len()];
    for (dx, dy, sigma, r) in [(1, 0, sx, rx), (0, 1, sy, ry)] {
        if r == 0 {
            continue;
        }
        let weights: Vec<f32> = (-r..=r)
            .map(|i| (-0.5 * (i as f32 / sigma).powi(2)).exp())
            .collect();
        let sum = weights.iter().sum::<f32>();
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0.; 4];
                for (j, &weight) in (-r..=r).zip(&weights) {
                    let xx = x + dx * j;
                    let yy = y + dy * j;
                    if xx < 0 || xx >= w || yy < 0 || yy >= h {
                        continue;
                    }
                    let pos = ((yy * w + xx) * 4) as usize;
                    let p = &layer.data[pos..pos + 4];
                    let a = p[3] as f32 * weight;
                    for k in 0..3 {
                        acc[k] += p[k] as f32 * a;
                    }
                    acc[3] += a;
                }
                let idx = ((y * w + x) * 4) as usize;
                let out = &mut scratch[idx..idx + 4];
                out[3] = (acc[3] / sum).round() as u8;
                if out[3] != 0 {
                    for k in 0..3 {
                        out[k] = (acc[k] / acc[3]).round() as u8;
                    }
                } else {
                    out.fill(0)
                }
            }
        }
        std::mem::swap(&mut scratch, &mut layer.data);
    }
}
