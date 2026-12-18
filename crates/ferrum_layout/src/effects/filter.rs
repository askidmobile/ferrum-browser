use super::scale;
use ferrum_css::effects::Effect;

fn matrix(pixel: u32, m: &[[f32; 4]; 3]) -> u32 {
    let [b, g, r, a] = pixel.to_le_bytes();
    if a == 0 {
        return 0;
    }
    // The matrices operate on straight sRGB. For a premultiplied surface
    // A * (M * RGB/A + bias) = M * RGB + A * bias.
    let channel = |[x, y, z, k]: [f32; 4]| {
        (r as f32 * x + g as f32 * y + b as f32 * z + a as f32 * k)
            .round()
            .clamp(0., a as f32) as u8
    };
    u32::from_le_bytes([channel(m[2]), channel(m[1]), channel(m[0]), a])
}

pub(super) fn apply(data: &mut [u32], stride: usize, w: usize, effects: &[Effect], z: f32) {
    let h = data.len().div_ceil(stride);
    let mut scratch = Vec::new();
    for &f in effects {
        match f {
            Effect::Opacity(op) => {
                let a = (op * 255.).round().clamp(0., 255.) as u8;
                for row in data.chunks_mut(stride) {
                    ferrum_platform::pixels::scale_premul_row(&mut row[..w], a);
                }
            }
            Effect::Blur(sigma) => blur(data, stride, w, h, sigma * z, &mut scratch),
            Effect::Shadow { x, y, sigma, color } => {
                if color.a == 0 {
                    continue;
                }
                let dx = (x * z).round() as i64;
                let dy = (y * z).round() as i64;
                let mut layer = Vec::new();
                if layer.try_reserve_exact(w * h).is_err() {
                    continue;
                }
                layer.resize(w * h, 0);
                let solid = scale(color.to_bgra_u32() | 0xff00_0000, color.a as u32);
                for (y, row) in data.chunks(stride).enumerate() {
                    let dst_y = (y as i64).saturating_add(dy);
                    if !(0..h as i64).contains(&dst_y) {
                        continue;
                    }
                    for (x, &p) in row[..w].iter().enumerate() {
                        let dst_x = (x as i64).saturating_add(dx);
                        if (0..w as i64).contains(&dst_x) {
                            layer[dst_y as usize * w + dst_x as usize] = scale(solid, p >> 24);
                        }
                    }
                }
                blur(&mut layer, w, w, h, sigma * z, &mut scratch);
                for (fg, bg) in data.chunks_mut(stride).zip(layer.chunks_exact_mut(w)) {
                    ferrum_platform::pixels::composite_premul(bg, &fg[..w], 255);
                    fg[..w].copy_from_slice(bg);
                }
            }
            other => {
                if let Some(m) = other.color_matrix() {
                    for row in data.chunks_mut(stride) {
                        for p in &mut row[..w] {
                            *p = matrix(*p, &m)
                        }
                    }
                }
            }
        }
    }
}

// Three sliding box convolutions approximate a Gaussian. Each row or
// column costs O(length), even for a large author-provided blur radius.
// Pixels outside the current group have zero coverage.
fn blur(data: &mut [u32], stride: usize, w: usize, h: usize, sigma: f32, scratch: &mut Vec<u32>) {
    if sigma <= 0.05 {
        return;
    }
    if scratch.len() < w * h {
        if scratch.try_reserve_exact(w * h - scratch.len()).is_err() {
            return;
        }
        scratch.resize(w * h, 0);
    }
    let sigma = sigma.min(128.);
    let low = (((4. * sigma * sigma + 1.).sqrt() - 1.) * 0.5).floor() as usize;
    let remaining = 3. * (sigma * sigma - (low * (low + 1)) as f32);
    let wide = (remaining / (2 * (low + 1)) as f32).clamp(0., 3.).round() as usize;
    // Keep the sum of per-pass variances close to sigma². Small sigmas
    // use a fractional radius-one kernel instead of rounding to identity.
    if sigma < 0.8 {
        let weight = (sigma * sigma * 0.5 * 256.).round().clamp(0., 85.) as u32;
        for y in 0..h {
            small(&data[y * stride..], 1, &mut scratch[y * w..], 1, w, weight);
        }
        for x in 0..w {
            small(&scratch[x..], w, &mut data[x..], stride, h, weight);
        }
        return;
    }
    for n in 0..3 {
        let r = low + usize::from(n < wide);
        if r == 0 {
            continue;
        }
        for y in 0..h {
            line(&data[y * stride..], 1, &mut scratch[y * w..], 1, w, r);
        }
        ferrum_platform::pixels::box_blur_vertical(&scratch, w, data, stride, w, h, r);
    }
}
fn small(src: &[u32], si: usize, dst: &mut [u32], di: usize, n: usize, k: u32) {
    for i in 0..n {
        let left = if i == 0 {
            [0; 4]
        } else {
            src[(i - 1) * si].to_le_bytes()
        };
        let right = if i + 1 < n {
            src[(i + 1) * si].to_le_bytes()
        } else {
            [0; 4]
        };
        let center = src[i * si].to_le_bytes();
        dst[i * di] = u32::from_le_bytes(std::array::from_fn(|j| {
            ((center[j] as u32 * (256 - 2 * k) + (left[j] as u32 + right[j] as u32) * k + 128) >> 8)
                as u8
        }));
    }
}
fn line(src: &[u32], si: usize, dst: &mut [u32], di: usize, n: usize, r: usize) {
    let mut sum = [0u32; 4];
    let count = (r * 2 + 1) as u64;
    // Exact fixed-point reciprocal for `count <= 4095` and `sum <= 255 * count`:
    // `(((v + r) as u64) * inv) >> 32 == (v + r) / count`.
    let inv = ((1u64 << 32) + count - 1) / count;
    let r32 = r as u32;
    let add = |sum: &mut [u32; 4], p: u32| {
        let [b, g, red, a] = p.to_le_bytes();
        sum[0] += b as u32;
        sum[1] += g as u32;
        sum[2] += red as u32;
        sum[3] += a as u32;
    };
    let sub = |sum: &mut [u32; 4], p: u32| {
        let [b, g, red, a] = p.to_le_bytes();
        sum[0] -= b as u32;
        sum[1] -= g as u32;
        sum[2] -= red as u32;
        sum[3] -= a as u32;
    };
    let div = |v: u32| -> u8 { (((v + r32) as u64 * inv) >> 32) as u8 };
    for i in 0..r.min(n) {
        add(&mut sum, src[i * si]);
    }
    if si == 1 && di == 1 {
        for i in 0..n {
            if i + r < n {
                add(&mut sum, src[i + r]);
            }
            dst[i] = u32::from_le_bytes([div(sum[0]), div(sum[1]), div(sum[2]), div(sum[3])]);
            if i >= r {
                sub(&mut sum, src[i - r]);
            }
        }
        return;
    }
    for i in 0..n {
        if i + r < n {
            add(&mut sum, src[(i + r) * si]);
        }
        dst[i * di] = u32::from_le_bytes([div(sum[0]), div(sum[1]), div(sum[2]), div(sum[3])]);
        if i >= r {
            sub(&mut sum, src[(i - r) * si]);
        }
    }
}
