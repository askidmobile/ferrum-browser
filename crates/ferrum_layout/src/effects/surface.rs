//! Composite the pixels of a transformed plane, including its descendants,
//! into its parent. All channels are premultiplied throughout interpolation.
use super::{over, scale};
use ferrum_css::matrix::Affine;
use ferrum_render::{ClipRect, Painter, canvas::ClipShape};

#[inline]
pub(super) fn lerp(a: u32, b: u32, t: u32) -> u32 {
    let f = |a: u32, b: u32| {
        (((a & 0xff00ff) * (256 - t) + (b & 0xff00ff) * t + 0x800080) >> 8) & 0xff00ff
    };
    f(a, b) | (f(a >> 8, b >> 8) << 8)
}
#[inline]
fn sample(p: &Painter, x: f32, y: f32) -> u32 {
    if !(x > -1. && y > -1. && x < p.width as f32 && y < p.height as f32) {
        return 0;
    }
    let u = x.floor() as i32;
    let v = y.floor() as i32;
    let tx = ((x - u as f32) * 256.).round() as u32;
    let ty = ((y - v as f32) * 256.).round() as u32;
    let get = |a: i32, b: i32| {
        if (a as u32) < p.width && (b as u32) < p.height {
            p.pixels[b as usize * p.width as usize + a as usize]
        } else {
            0
        }
    };
    let top_left = get(u, v);
    if tx == 0 && ty == 0 {
        return top_left;
    }
    lerp(
        lerp(top_left, get(u + 1, v), tx),
        lerp(get(u, v + 1), get(u + 1, v + 1), tx),
        ty,
    )
}
pub(super) fn composite(
    dest: &mut Painter,
    src: &Painter,
    area: ClipRect,
    inverse: Affine,
    alpha: u32,
    curves: &[ClipShape],
) {
    let pure_translate = inverse.a == 1.
        && inverse.b == 0.
        && inverse.c == 0.
        && inverse.d == 1.
        && inverse.e.fract() == 0.
        && inverse.f.fract() == 0.;
    let alpha_u8 = alpha.min(255) as u8;
    let axis_aligned = inverse.b == 0. && inverse.c == 0.;
    let area = area.intersect(dest.current_clip());
    if area.is_empty() {
        return;
    }
    for y in area.y0..area.y1 {
        let pos = dest.row_offset(y) + area.x0 as usize;
        let row = &mut dest.pixels[pos..pos + (area.x1 - area.x0) as usize];
        let fy = y as f32 + 0.5;
        let row_full_curve = curves.is_empty()
            || curves
                .iter()
                .all(|c| c.full_row(area.x0 as f32 + 0.5, area.x1 as f32 - 0.5, fy));
        if pure_translate && row_full_curve {
            let sy = y.saturating_add(inverse.f as i32);
            let sx = area.x0.saturating_add(inverse.e as i32);
            if (sy as u32) >= src.height || sx < 0 || (sx as usize) + row.len() > src.width as usize
            {
                continue;
            }
            let i = sy as usize * src.width as usize + sx as usize;
            let n = row.len();
            ferrum_platform::pixels::composite_premul(row, &src.pixels[i..i + n], alpha_u8);
            continue;
        }
        if axis_aligned && row_full_curve {
            let src_y = inverse.d * fy + inverse.f - 0.5;
            if !(src_y > -1. && src_y < src.height as f32) {
                continue;
            }
            let v = src_y.floor() as i32;
            let ty = ((src_y - v as f32) * 256.).round() as u32;
            let row0_ok = (v as u32) < src.height;
            let row1_ok = ((v + 1) as u32) < src.height;
            let src_w = src.width as usize;
            let r0 = if row0_ok { v as usize * src_w } else { 0 };
            let r1 = if row1_ok { (v + 1) as usize * src_w } else { 0 };
            for (dx, d) in row.iter_mut().enumerate() {
                let fx = (area.x0 as usize + dx) as f32 + 0.5;
                let src_x = inverse.a * fx + inverse.e - 0.5;
                if !(src_x > -1. && src_x < src.width as f32) {
                    continue;
                }
                let u = src_x.floor() as i32;
                let tx = ((src_x - u as f32) * 256.).round() as u32;
                let c0_ok = (u as u32) < src.width;
                let c1_ok = ((u + 1) as u32) < src.width;
                let tl = if row0_ok && c0_ok { src.pixels[r0 + u as usize] } else { 0 };
                let value = if tx == 0 && ty == 0 {
                    tl
                } else {
                    let tr = if row0_ok && c1_ok { src.pixels[r0 + (u + 1) as usize] } else { 0 };
                    let bl = if row1_ok && c0_ok { src.pixels[r1 + u as usize] } else { 0 };
                    let br = if row1_ok && c1_ok { src.pixels[r1 + (u + 1) as usize] } else { 0 };
                    lerp(lerp(tl, tr, tx), lerp(bl, br, tx), ty)
                };
                if value != 0 {
                    *d = over(scale(value, alpha), *d);
                }
            }
            continue;
        }
        for (dx, d) in row.iter_mut().enumerate() {
            let fx = (area.x0 as usize + dx) as f32 + 0.5;
            let (x, y) = inverse.point(fx, fy);
            let value = sample(src, x - 0.5, y - 0.5);
            if value == 0 {
                continue;
            }
            let mut a = alpha;
            for curve in curves {
                a = (a as f32 * curve.coverage(fx, fy)).round() as u32;
            }
            *d = over(scale(value, a), *d);
        }
    }
}
