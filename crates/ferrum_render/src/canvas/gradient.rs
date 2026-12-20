//! Clip before sampling. Horizontal and vertical gradients can reuse
//! their samples across a whole row/column. Composite the fully covered
//! interior through the same SIMD kernel used to draw image rows.
use super::*;

impl Painter {
    #[allow(clippy::too_many_arguments)]
    pub fn fill_shaded_rounded(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        radii: [f32; 4],
        varies_x: bool,
        varies_y: bool,
        sample: impl Fn(f32, f32) -> [u8; 4],
    ) {
        if !(width > 0. && height > 0.) {
            return;
        }
        let clip = self.current_clip();
        let x0 = (x.floor() as i32).max(clip.x0);
        let x1 = ((x + width).ceil() as i32).min(clip.x1);
        let y0 = (y.floor() as i32).max(clip.y0);
        let y1 = ((y + height).ceil() as i32).min(clip.y1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        if self.recorder.is_some() {
            let cols = if varies_x { (x1 - x0) as usize } else { 1 };
            let rows = if varies_y { (y1 - y0) as usize } else { 1 };
            let row_stride_bytes = cols * 4;
            let total_bytes = rows.saturating_mul(row_stride_bytes);
            let rec = self.recorder.as_mut().unwrap();
            let data_off = rec.shaded_arena.len();
            rec.shaded_arena.reserve(total_bytes);
            for ry in 0..rows {
                let y_pixel = (y0 + ry as i32) as f32 + 0.5;
                for rx in 0..cols {
                    let fx = (x0 + rx as i32) as f32 + 0.5 - x;
                    rec.shaded_arena
                        .extend_from_slice(&sample(fx, y_pixel - y));
                }
            }
            rec.ops.push(PaintOp::ShadedRounded {
                y0,
                y1,
                x,
                y,
                width,
                height,
                radii,
                sample_x0: x0,
                sample_y0: y0,
                varies_x,
                varies_y,
                data_off,
                row_stride_bytes,
            });
            return;
        }
        let r = clamp_radii(radii, width, height);
        let radius = r.into_iter().fold(0., f32::max);
        let (hw, hh) = (width * 0.5, height * 0.5);
        let (cx, cy) = (x + hw, y + hh);
        let mut row = std::mem::take(&mut self.row_buf);
        row.resize(if varies_x { (x1 - x0) as usize * 4 } else { 4 }, 0);
        for py in y0..y1 {
            let y_pixel = py as f32 + 0.5;
            let fy = y_pixel - cy;
            if varies_y || py == y0 {
                for (i, rgba) in row.chunks_exact_mut(4).enumerate() {
                    let fx = (x0 + i as i32) as f32 + 0.5 - x;
                    rgba.copy_from_slice(&sample(fx, y_pixel - y));
                }
            }
            let (mut begin, mut end) = interior_span(cx, hw, hh, fy, radius, x0, x1);
            if begin < end {
                if !varies_x {
                    self.fill_span(begin, end, py, [row[0], row[1], row[2], row[3]]);
                } else {
                    (begin, end) = self.inner_clip_span(begin, end, py);
                    if begin < end {
                        let offset = self.row_offset(py) + begin as usize;
                        let count = (end - begin) as usize;
                        let start = (begin - x0) as usize * 4;
                        ferrum_platform::pixels::composite(
                            &mut self.pixels[offset..offset + count],
                            &row[start..start + count * 4],
                        );
                    }
                }
            }
            for px in (x0..begin).chain(end..x1) {
                let fx = px as f32 + 0.5 - cx;
                let cov = (0.5 - sdf_rounded_box(fx, fy, hw, hh, r)).clamp(0., 1.);
                if cov > 0.002 {
                    let k = if varies_x { (px - x0) as usize * 4 } else { 0 };
                    let a = (row[k + 3] as f32 * cov).round() as u8;
                    self.blend_px(px, py, row[k], row[k + 1], row[k + 2], a);
                }
            }
        }
        self.row_buf = row;
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn replay_shaded_rounded(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        radii: [f32; 4],
        sample_x0: i32,
        sample_y0: i32,
        varies_x: bool,
        varies_y: bool,
        arena: &[u8],
        data_off: usize,
        row_stride_bytes: usize,
    ) {
        let clip = self.current_clip();
        let x0 = (x.floor() as i32).max(clip.x0).max(sample_x0);
        let x1 = ((x + width).ceil() as i32).min(clip.x1);
        let y0 = (y.floor() as i32).max(clip.y0).max(sample_y0);
        let y1 = ((y + height).ceil() as i32).min(clip.y1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let r = clamp_radii(radii, width, height);
        let radius = r.into_iter().fold(0., f32::max);
        let (hw, hh) = (width * 0.5, height * 0.5);
        let (cx, cy) = (x + hw, y + hh);
        for py in y0..y1 {
            let y_pixel = py as f32 + 0.5;
            let fy = y_pixel - cy;
            let row_idx = if varies_y { (py - sample_y0) as usize } else { 0 };
            let row_start = data_off + row_idx * row_stride_bytes;
            let row = &arena[row_start..row_start + row_stride_bytes];
            let (mut begin, mut end) = interior_span(cx, hw, hh, fy, radius, x0, x1);
            if begin < end {
                if !varies_x {
                    self.fill_span(begin, end, py, [row[0], row[1], row[2], row[3]]);
                } else {
                    (begin, end) = self.inner_clip_span(begin, end, py);
                    if begin < end {
                        let offset = self.row_offset(py) + begin as usize;
                        let count = (end - begin) as usize;
                        let start = (begin - sample_x0) as usize * 4;
                        ferrum_platform::pixels::composite(
                            &mut self.pixels[offset..offset + count],
                            &row[start..start + count * 4],
                        );
                    }
                }
            }
            for px in (x0..begin).chain(end..x1) {
                let fx = px as f32 + 0.5 - cx;
                let cov = (0.5 - sdf_rounded_box(fx, fy, hw, hh, r)).clamp(0., 1.);
                if cov > 0.002 {
                    let k = if varies_x { (px - sample_x0) as usize * 4 } else { 0 };
                    let a = (row[k + 3] as f32 * cov).round() as u8;
                    self.blend_px(px, py, row[k], row[k + 1], row[k + 2], a);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipping_and_simd_rows_match_individual_samples() {
        let (x, y, w, h) = (2.4, 1.7, 47.5, 24.25);
        let radii = [9., 4., 6., 2.];
        for (vary_x, vary_y) in [(true, false), (false, true), (true, true)] {
            let sample = |px: f32, py: f32| {
                let a = if vary_x { px as u8 } else { 7 };
                let b = if vary_y { py as u8 } else { 8 };
                [a * 3, b * 5, 201, (a + b) * 3]
            };
            let mut vector = Painter::new(54, 30);
            let mut reference = Painter::new(54, 30);
            for painter in [&mut vector, &mut reference] {
                painter.pixels.fill(0xff243c6b);
                painter.push_rounded_clip(5., 0., 48., 29., [6.; 4]);
            }
            vector.fill_shaded_rounded(x, y, w, h, radii, vary_x, vary_y, sample);
            let (cx, cy) = (x + w * 0.5, y + h * 0.5);
            for py in 0..29 {
                for px in 5..53 {
                    let (fx, fy) = (px as f32 + 0.5, py as f32 + 0.5);
                    let cov = (0.5 - sdf_rounded_box(fx - cx, fy - cy, w * 0.5, h * 0.5, radii))
                        .clamp(0., 1.);
                    let [red, green, blue, a] = sample(fx - x, fy - y);
                    reference.blend_px(px, py, red, green, blue, (a as f32 * cov).round() as u8);
                }
            }
            let different = vector
                .pixels
                .iter()
                .zip(&reference.pixels)
                .filter(|(a, b)| a != b)
                .count();
            assert_eq!(different, 0, "varying in x={vary_x}, y={vary_y}");
        }
    }
}
