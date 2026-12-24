//! Sampling for drawImage. Use the inverse affine transform at destination
//! pixel centers. Sampling unassociated color directly would produce a
//! colored fringe when a transparent source borders an opaque sprite.
use super::Canvas2dContext;

fn normalize([mut x, mut y, mut w, mut h]: [f32; 4]) -> Option<[f32; 4]> {
    if w < 0. {
        x += w;
        w = -w;
    }
    if h < 0. {
        y += h;
        h = -h;
    }
    let rect = [x, y, w, h];
    (w > 0. && h > 0. && rect.iter().all(|n| n.is_finite())).then_some(rect)
}

struct Source<'a> {
    data: &'a [u8],
    width: usize,
    height: usize,
}
impl Source<'_> {
    #[inline]
    fn at(&self, x: usize, y: usize) -> [u8; 4] {
        let i = (y * self.width + x) * 4;
        self.data[i..i + 4].try_into().unwrap()
    }
    fn smooth(&self, x: f32, y: f32) -> [u8; 4] {
        let x = (x - 0.5).max(0.);
        let y = (y - 0.5).max(0.);
        let (l, t) = (x as usize, y as usize);
        let (r, b) = ((l + 1).min(self.width - 1), (t + 1).min(self.height - 1));
        let (fx, fy) = (x.fract(), y.fract());
        if fx == 0. && fy == 0. {
            return self.at(l, t);
        }
        let mut color = [0.; 3];
        let mut alpha = 0.;
        for (pixel, weight) in [
            (self.at(l, t), (1. - fx) * (1. - fy)),
            (self.at(r, t), fx * (1. - fy)),
            (self.at(l, b), (1. - fx) * fy),
            (self.at(r, b), fx * fy),
        ] {
            let k = weight * pixel[3] as f32;
            alpha += k;
            for ch in 0..3 {
                color[ch] += k * pixel[ch] as f32
            }
        }
        if alpha <= 0. {
            return [0; 4];
        }
        [
            (color[0] / alpha).round() as u8,
            (color[1] / alpha).round() as u8,
            (color[2] / alpha).round() as u8,
            alpha.round() as u8,
        ]
    }
}

impl Canvas2dContext {
    pub fn draw_image(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
        source: [f32; 4],
        destination: [f32; 4],
    ) {
        let Some([sx, sy, sw, sh]) = normalize(source) else {
            return;
        };
        let Some([dx, dy, dw, dh]) = normalize(destination) else {
            return;
        };
        let w = width as usize;
        let h = height as usize;
        if w == 0
            || h == 0
            || w.checked_mul(h)
                .and_then(|n| n.checked_mul(4))
                .is_none_or(|len| len > rgba.len())
        {
            return;
        }
        let image = Source {
            data: rgba,
            width: w,
            height: h,
        };
        let [a, b, c, d, e, f] = self.state.transform;
        let det = a * d - b * c;
        if !det.is_finite() || det == 0. {
            return;
        }
        let corners = [
            self.tx(dx, dy),
            self.tx(dx + dw, dy),
            self.tx(dx, dy + dh),
            self.tx(dx + dw, dy + dh),
        ];
        if corners
            .iter()
            .any(|(x, y)| !x.is_finite() || !y.is_finite())
        {
            return;
        }
        let left = corners
            .iter()
            .map(|p| p.0)
            .fold(f32::INFINITY, f32::min)
            .floor()
            .max(0.) as i32;
        let top = corners
            .iter()
            .map(|p| p.1)
            .fold(f32::INFINITY, f32::min)
            .floor()
            .max(0.) as i32;
        let right = corners
            .iter()
            .map(|p| p.0)
            .fold(f32::NEG_INFINITY, f32::max)
            .ceil()
            .min(self.surface.width as f32) as i32;
        let bottom = corners
            .iter()
            .map(|p| p.1)
            .fold(f32::NEG_INFINITY, f32::max)
            .ceil()
            .min(self.surface.height as f32) as i32;
        let smooth = self.state.image_smoothing;
        self.begin_draw();
        for iy in top..bottom {
            let y = iy as f32 + 0.5 - f;
            for ix in left..right {
                let x = ix as f32 + 0.5 - e;
                let u = ((d * x - c * y) / det - dx) / dw;
                let v = ((a * y - b * x) / det - dy) / dh;
                if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
                    continue;
                }
                let (x, y) = (sx + u * sw, sy + v * sh);
                if !(0.0..width as f32).contains(&x) || !(0.0..height as f32).contains(&y) {
                    continue;
                }
                let pixel = if smooth {
                    image.smooth(x, y)
                } else {
                    image.at(x as usize, y as usize)
                };
                if pixel[3] == 255
                    && self.state.global_alpha == 1.
                    && self.state.clip.is_none()
                    && self.state.composite_operation == super::CompositeOperation::SourceOver
                {
                    self.surface.set_pixel(ix as u32, iy as u32, pixel);
                } else {
                    self.blend_surface(ix, iy, pixel, 1.);
                }
            }
        }
        self.end_draw();
    }
}

// Intersect spans in a widened type first. Coordinates can be at either
// end of the signed 32-bit range, including a negative dirty width.
fn span(a: i64, b: i64, src_len: u32, offset: i64, dest_len: u32) -> std::ops::Range<i64> {
    a.min(b).max(0).max(-offset)..a.max(b).min(src_len as i64).min(dest_len as i64 - offset)
}

impl Canvas2dContext {
    pub fn put_image_data(&mut self, rgba: &[u8], w: u32, h: u32, dx: i32, dy: i32) {
        self.put_image_rect(rgba, w, h, (dx, dy), None);
    }

    pub fn put_image_rect(
        &mut self,
        rgba: &[u8],
        w: u32,
        h: u32,
        offset: (i32, i32),
        dirty: Option<[i32; 4]>,
    ) {
        if w as u64 * h as u64 > (rgba.len() / 4) as u64 {
            return;
        }
        let (dx, dy) = (offset.0 as i64, offset.1 as i64);
        let [x, y, dw, dh] = dirty
            .map(|r| r.map(i64::from))
            .unwrap_or([0, 0, w as i64, h as i64]);
        let stride = self.surface.width;
        let cols = span(x, x + dw, w, dx, stride);
        if cols.is_empty() {
            return;
        }
        let size = (cols.end - cols.start) as usize * 4;
        for row in span(y, y + dh, h, dy, self.surface.height) {
            let si = (row * w as i64 + cols.start) as usize * 4;
            let di = ((row + dy) * stride as i64 + cols.start + dx) as usize * 4;
            self.surface.data[di..di + size].copy_from_slice(&rgba[si..si + size]);
        }
    }

    pub fn get_image_data(&self, sx: i32, sy: i32, sw: u32, sh: u32) -> Vec<u8> {
        if sw as u64 * sh as u64 > 4096 * 4096 {
            return vec![];
        }
        let mut out = vec![0; sw as usize * sh as usize * 4];
        let (dx, dy) = (-(sx as i64), -(sy as i64));
        let (w, h) = (self.surface.width, self.surface.height);
        let cols = span(0, w as i64, w, dx, sw);
        if cols.is_empty() {
            return out;
        }
        let size = (cols.end - cols.start) as usize * 4;
        for row in span(0, h as i64, h, dy, sh) {
            let si = (row * w as i64 + cols.start) as usize * 4;
            let di = ((row + dy) * sw as i64 + cols.start + dx) as usize * 4;
            out[di..di + size].copy_from_slice(&self.surface.data[si..si + size]);
        }
        out
    }
}
