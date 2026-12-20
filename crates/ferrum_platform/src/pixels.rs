//! Exact integer source-over compositing, solid fills, glyph mask blitting,
//! bilinear resampling, vertical box blur, and overlapping scroll-blits for the
//! browser's premultiplied BGRA surface. All CPU feature selection and unsafe
//! x86-64 AVX2 `asm!` kernels stay strictly isolated here.

#[cfg(target_arch = "x86_64")]
mod asm_x64;

#[cfg(target_arch = "x86_64")]
#[inline]
fn use_avx2() -> bool {
    !cfg!(feature = "portable-pixels") && std::is_x86_feature_detected!("avx2")
}

pub fn backend() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    if use_avx2() {
        return "AVX2";
    }
    "portable"
}

/// Fast solid `u32` fill using unrolled 128-byte/iter AVX2 `vmovdqu` stores.
pub fn fill_solid(dst: &mut [u32], pixel: u32) {
    if dst.is_empty() {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    let done = if dst.len() >= 8 && use_avx2() {
        let done = dst.len() & !7;
        // SAFETY: AVX2 detected; `dst[..done]` is a non-empty multiple of 8 `u32`s.
        unsafe {
            asm_x64::fill_solid_u32_avx2_asm(&mut dst[..done], pixel);
        }
        done
    } else {
        0
    };
    #[cfg(not(target_arch = "x86_64"))]
    let done = 0;
    for x in &mut dst[done..] {
        *x = pixel;
    }
}

#[inline]
fn blend(dst: u32, [r, g, b, a]: [u8; 4]) -> u32 {
    if a == 0 {
        return dst;
    }
    if a == 255 {
        return u32::from_le_bytes([b, g, r, 255]);
    }
    let alpha = u32::from(a);
    let lane = |v: u8, shift: u32| {
        (u32::from(v) * alpha + ((dst >> shift) & 255) * (255 - alpha) + 127) / 255
    };
    lane(255, 24) << 24 | lane(r, 16) << 16 | lane(g, 8) << 8 | lane(b, 0)
}

pub fn overlay(row: &mut [u32], rgba: [u8; 4]) {
    if rgba[3] == 0 || row.is_empty() {
        return;
    }
    if rgba[3] == 255 {
        fill_solid(row, u32::from_le_bytes([rgba[2], rgba[1], rgba[0], 255]));
        return;
    }
    #[cfg(target_arch = "x86_64")]
    let done = if row.len() >= 8 && use_avx2() {
        let done = row.len() & !7;
        // SAFETY: CPU detection above. The nonempty prefix contains whole
        // groups of eight pixels, and is borrowed exclusively for this call.
        unsafe {
            asm_x64::fill_alpha_span_avx2_asm(&mut row[..done], rgba);
        }
        done
    } else {
        0
    };
    #[cfg(not(target_arch = "x86_64"))]
    let done = 0;
    for x in &mut row[done..] {
        *x = blend(*x, rgba);
    }
}

pub fn composite(row: &mut [u32], rgba: &[u8]) {
    assert_eq!(rgba.len(), row.len() * 4);
    #[cfg(target_arch = "x86_64")]
    let done = if row.len() >= 8 && use_avx2() {
        let done = row.len() & !7;
        // SAFETY: both non-aliasing slices contain at least done * 4 bytes.
        unsafe {
            asm_x64::composite_rgba_avx2_asm(&mut row[..done], &rgba[..done * 4]);
        }
        done
    } else {
        0
    };
    #[cfg(not(target_arch = "x86_64"))]
    let done = 0;
    for (dst, c) in row[done..].iter_mut().zip(rgba[done * 4..].chunks_exact(4)) {
        *dst = blend(*dst, c.try_into().unwrap());
    }
}

/// Fast write-only RGBA -> premultiplied BGRA blit when every source pixel is
/// known opaque (`alpha == 255`) and layer opacity is `1.0`, skipping destination
/// framebuffer reads and alpha-blend arithmetic.
pub fn copy_opaque_rgba_to_bgra(row: &mut [u32], rgba: &[u8]) {
    assert_eq!(rgba.len(), row.len() * 4);
    if row.is_empty() {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    let done = if row.len() >= 8 && use_avx2() {
        let done = row.len() & !7;
        // SAFETY: AVX2 detected; non-aliasing slices contain exact 32-byte chunks.
        unsafe {
            asm_x64::copy_opaque_rgba_to_bgra_avx2_asm(&mut row[..done], &rgba[..done * 4]);
        }
        done
    } else {
        0
    };
    #[cfg(not(target_arch = "x86_64"))]
    let done = 0;
    for (dst, c) in row[done..].iter_mut().zip(rgba[done * 4..].chunks_exact(4)) {
        *dst = u32::from_le_bytes([c[2], c[1], c[0], 255]);
    }
}

#[inline]
fn scale_premul(pixel: u32, alpha: u32) -> u32 {
    if alpha >= 255 {
        return pixel;
    }
    let pair = |x: u32| {
        let product = (x & 0xff00ff) * alpha + 0x800080;
        ((product + ((product >> 8) & 0xff00ff)) >> 8) & 0xff00ff
    };
    pair(pixel) | (pair(pixel >> 8) << 8)
}

#[inline]
fn over_premul(fg: u32, bg: u32) -> u32 {
    let a = fg >> 24;
    if a == 0 {
        return bg;
    }
    if a == 255 {
        return fg;
    }
    fg + scale_premul(bg, 255 - a)
}

/// Premultiplied BGRA source-over with an extra layer opacity `alpha` (`0..=255`).
pub fn composite_premul(dst: &mut [u32], src: &[u32], alpha: u8) {
    assert_eq!(dst.len(), src.len());
    if alpha == 0 || dst.is_empty() {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    let done = if dst.len() >= 8 && use_avx2() {
        let done = dst.len() & !7;
        // SAFETY: AVX2 support verified above; both non-aliasing slices contain
        // exact groups of 8 pixels (`done` u32 elements).
        unsafe {
            asm_x64::composite_premul_avx2_asm(&mut dst[..done], &src[..done], alpha);
        }
        done
    } else {
        0
    };
    #[cfg(not(target_arch = "x86_64"))]
    let done = 0;
    let a = u32::from(alpha);
    for (d, &s) in dst[done..].iter_mut().zip(&src[done..]) {
        if s != 0 {
            *d = over_premul(scale_premul(s, a), *d);
        }
    }
}

/// Scales every premultiplied BGRA pixel in `row` by `alpha / 255` in place.
pub fn scale_premul_row(row: &mut [u32], alpha: u8) {
    if alpha == 255 || row.is_empty() {
        return;
    }
    if alpha == 0 {
        fill_solid(row, 0);
        return;
    }
    #[cfg(target_arch = "x86_64")]
    let done = if row.len() >= 8 && use_avx2() {
        let done = row.len() & !7;
        // SAFETY: AVX2 verified; `row[..done]` is a non-empty multiple of 8 pixels.
        unsafe {
            asm_x64::scale_premul_row_avx2_asm(&mut row[..done], alpha);
        }
        done
    } else {
        0
    };
    #[cfg(not(target_arch = "x86_64"))]
    let done = 0;
    let a = u32::from(alpha);
    for p in &mut row[done..] {
        *p = scale_premul(*p, a);
    }
}

/// Horizontal bilinear sampling positions in a source scanline.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Sample {
    pub left: usize,
    pub right: usize,
    pub mix: f32,
}

/// Fused bilinear resampling + opaque RGBA->BGRA write-only store directly into
/// `dst: &mut [u32]` when the source bitmap is opaque and `opacity == 1.0`.
/// Skips `row_buf` L1 write/read, destination framebuffer reads, and alpha math.
/// When `bounds_prechecked` is `true`, the caller has NOT bypassed safety — we
/// still verify endpoints in O(1) for monotonically non-decreasing `samples`
/// (falling back to `.iter().all(...)` otherwise).
pub fn resample_opaque_to_bgra(
    dst: &mut [u32],
    top: &[u8],
    bottom: &[u8],
    samples: &[Sample],
    ty: f32,
) {
    assert_eq!(dst.len(), samples.len());
    if dst.is_empty() {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    let done = if samples.len() >= 4 && (0.0..=1.0).contains(&ty) && use_avx2() {
        let vec_n = samples.len() & !1;
        let max_px = top.len().min(bottom.len()) / 4;
        let first = samples[0];
        let last = samples[vec_n - 1];
        let bounds_ok = first.left < max_px
            && first.right < max_px
            && last.left < max_px
            && last.right < max_px
            && samples[..vec_n]
                .iter()
                .all(|s| s.left < max_px && s.right < max_px);
        if bounds_ok {
            // SAFETY: AVX2 detected, `vec_n` is a non-zero even count, and every
            // `left`/`right` index in `samples[..vec_n]` was verified `< max_px`.
            unsafe {
                asm_x64::resample_row_opaque_bgra_avx2_asm(
                    &mut dst[..vec_n],
                    top,
                    bottom,
                    &samples[..vec_n],
                    ty,
                );
            }
            vec_n
        } else {
            0
        }
    } else {
        0
    };
    #[cfg(not(target_arch = "x86_64"))]
    let done = 0;
    let inv_ty = 1.0 - ty;
    for (out_px, s) in dst[done..].iter_mut().zip(&samples[done..]) {
        let tx = s.mix;
        let inv_tx = 1.0 - tx;
        let l = s.left * 4;
        let r = s.right * 4;
        let r_ch = ((top[l] as f32 * inv_tx + top[r] as f32 * tx) * inv_ty
            + (bottom[l] as f32 * inv_tx + bottom[r] as f32 * tx) * ty)
            .round() as u8;
        let g_ch = ((top[l + 1] as f32 * inv_tx + top[r + 1] as f32 * tx) * inv_ty
            + (bottom[l + 1] as f32 * inv_tx + bottom[r + 1] as f32 * tx) * ty)
            .round() as u8;
        let b_ch = ((top[l + 2] as f32 * inv_tx + top[r + 2] as f32 * tx) * inv_ty
            + (bottom[l + 2] as f32 * inv_tx + bottom[r + 2] as f32 * tx) * ty)
            .round() as u8;
        *out_px = u32::from_le_bytes([b_ch, g_ch, r_ch, 255]);
    }
}

/// Resample two scanlines. Preserve the original two rounding points (RGBA
/// first, opacity second) so this fast path matches edge pixels exactly.
pub fn resample(
    out: &mut [u8],
    top: &[u8],
    bottom: &[u8],
    samples: &[Sample],
    ty: f32,
    opacity: f32,
) {
    assert_eq!(out.len(), samples.len() * 4);
    #[cfg(target_arch = "x86_64")]
    let done = if samples.len() >= 4
        && opacity.is_finite()
        && (0.0..=1.0).contains(&opacity)
        && (0.0..=1.0).contains(&ty)
        && use_avx2()
    {
        let vec_n = samples.len() & !1;
        let max_px = top.len().min(bottom.len()) / 4;
        if samples[..vec_n]
            .iter()
            .all(|s| s.left < max_px && s.right < max_px)
        {
            // SAFETY: AVX2 detected, `vec_n` is a non-zero even count, and every
            // `left`/`right` index in `samples[..vec_n]` was verified `< max_px`.
            unsafe {
                asm_x64::resample_row_bilinear_avx2_asm(
                    &mut out[..vec_n * 4],
                    top,
                    bottom,
                    &samples[..vec_n],
                    ty,
                    opacity,
                );
            }
            vec_n
        } else {
            0
        }
    } else {
        0
    };
    #[cfg(not(target_arch = "x86_64"))]
    let done = 0;
    scalar_sample(
        &mut out[done * 4..],
        top,
        bottom,
        &samples[done..],
        ty,
        opacity,
    );
}

fn scalar_sample(
    out: &mut [u8],
    top: &[u8],
    bottom: &[u8],
    samples: &[Sample],
    ty: f32,
    opacity: f32,
) {
    for (dst, s) in out.chunks_exact_mut(4).zip(samples) {
        let tx = s.mix;
        for k in 0..4 {
            let a = top[s.left * 4 + k] as f32 * (1. - tx) + top[s.right * 4 + k] as f32 * tx;
            let b =
                bottom[s.left * 4 + k] as f32 * (1. - tx) + bottom[s.right * 4 + k] as f32 * tx;
            dst[k] = (a * (1. - ty) + b * ty).round() as u8;
        }
        dst[3] = (dst[3] as f32 * opacity).round() as u8;
    }
}

/// Paint a rectangular part of an 8-bit glyph mask. The two strides may
/// differ and both slices may start in the middle of their first row.
pub fn glyph(
    dst: &mut [u32],
    stride: usize,
    mask: &[u8],
    pitch: usize,
    width: usize,
    height: usize,
    rgba: [u8; 4],
) {
    if width == 0 || height == 0 || rgba[3] == 0 {
        return;
    }
    let fits = |stride: usize, len: usize| {
        width <= stride
            && (height - 1)
                .checked_mul(stride)
                .and_then(|n| n.checked_add(width))
                .is_some_and(|n| n <= len)
    };
    assert!(fits(stride, dst.len()) && fits(pitch, mask.len()));
    #[cfg(target_arch = "x86_64")]
    if width >= 4 && use_avx2() {
        // SAFETY: CPU support and both source and destination rectangles
        // were checked above.
        unsafe {
            asm_x64::glyph_blend_avx2_asm(dst, stride, mask, pitch, width, height, rgba);
        }
        let end = width & !3;
        if end < width {
            for y in 0..height {
                glyph_tail(
                    &mut dst[y * stride + end..y * stride + width],
                    &mask[y * pitch + end..y * pitch + width],
                    rgba,
                );
            }
        }
        return;
    }
    for y in 0..height {
        glyph_tail(
            &mut dst[y * stride..y * stride + width],
            &mask[y * pitch..y * pitch + width],
            rgba,
        );
    }
}

/// Paint the same 1D 8-bit coverage `mask_row` across `height` consecutive rows
/// of `dst` (stride `stride`). Used for vertical box-shadow side strips.
pub fn glyph_repeat_row(
    dst: &mut [u32],
    stride: usize,
    mask_row: &[u8],
    width: usize,
    height: usize,
    rgba: [u8; 4],
) {
    if width == 0 || height == 0 || rgba[3] == 0 {
        return;
    }
    let dst_fits = width <= stride
        && (height - 1)
            .checked_mul(stride)
            .and_then(|n| n.checked_add(width))
            .is_some_and(|n| n <= dst.len());
    assert!(dst_fits && width <= mask_row.len());
    #[cfg(target_arch = "x86_64")]
    if width >= 4 && use_avx2() {
        // SAFETY: CPU support verified; `dst` 2D bounds checked and `mask_row.len() >= width`
        // with `pitch == 0` repeating the single mask row safely across all `height` rows.
        unsafe {
            asm_x64::glyph_blend_avx2_asm(dst, stride, mask_row, 0, width, height, rgba);
        }
        let end = width & !3;
        if end < width {
            let tail_mask = &mask_row[end..width];
            for y in 0..height {
                glyph_tail(
                    &mut dst[y * stride + end..y * stride + width],
                    tail_mask,
                    rgba,
                );
            }
        }
        return;
    }
    let row_mask = &mask_row[..width];
    for y in 0..height {
        glyph_tail(&mut dst[y * stride..y * stride + width], row_mask, rgba);
    }
}

#[inline]
fn glyph_tail(dst: &mut [u32], mask: &[u8], [r, g, b, a]: [u8; 4]) {
    for (d, &coverage) in dst.iter_mut().zip(mask) {
        if coverage == 0 {
            continue;
        }
        let opacity = (a as u32 * coverage as u32 + 127) / 255;
        *d = blend(*d, [r, g, b, opacity as u8]);
    }
}

/// Shift contiguous rows `[y0 .. y0 + height)` vertically in-place by `delta_y`
/// rows (`delta_y > 0` = scrolled down, moves pixels UP; `delta_y < 0` = scrolled
/// up, moves pixels DOWN). Overlap-safe for every `delta_y` and `stride`.
pub fn shift_rows(
    pixels: &mut [u32],
    stride: usize,
    y0: usize,
    height: usize,
    delta_y: isize,
) {
    let shift = delta_y.unsigned_abs();
    if stride == 0 || height == 0 || shift == 0 || shift >= height {
        return;
    }
    let end_row = y0.checked_add(height).expect("shift_rows row overflow");
    let needed = end_row.checked_mul(stride).expect("shift_rows size overflow");
    assert!(needed <= pixels.len());

    let count = (height - shift) * stride;
    #[cfg(target_arch = "x86_64")]
    if count >= 8 && use_avx2() {
        // SAFETY: AVX2 detected; `(y0 + height) * stride <= pixels.len()` checked above.
        unsafe {
            asm_x64::scroll_shift_rows_avx2_asm(pixels, stride, y0, height, delta_y);
        }
        return;
    }

    if delta_y > 0 {
        let src_start = (y0 + shift) * stride;
        let dst_start = y0 * stride;
        pixels.copy_within(src_start..src_start + count, dst_start);
    } else {
        let src_start = y0 * stride;
        let dst_start = (y0 + shift) * stride;
        pixels.copy_within(src_start..src_start + count, dst_start);
    }
}

/// Shift a sub-rectangle `[x0 .. x0 + width) x [y0 .. y0 + height)` vertically
/// in-place by `delta_y` rows (`delta_y > 0` moves pixels UP; `delta_y < 0` moves
/// pixels DOWN). Delegates to contiguous [`shift_rows`] when `x0 == 0 && width == stride`.
#[allow(clippy::too_many_arguments)]
pub fn shift_rect_rows(
    pixels: &mut [u32],
    stride: usize,
    x0: usize,
    y0: usize,
    width: usize,
    height: usize,
    delta_y: isize,
) {
    let shift = delta_y.unsigned_abs();
    if stride == 0 || width == 0 || height == 0 || shift == 0 || shift >= height {
        return;
    }
    assert!(x0.checked_add(width).is_some_and(|x1| x1 <= stride));
    if x0 == 0 && width == stride {
        shift_rows(pixels, stride, y0, height, delta_y);
        return;
    }
    let end_row = y0.checked_add(height).expect("shift_rect_rows row overflow");
    let needed = end_row
        .checked_mul(stride)
        .expect("shift_rect_rows size overflow");
    assert!(needed <= pixels.len());

    let move_rows = height - shift;
    #[cfg(target_arch = "x86_64")]
    let use_vec = width >= 8 && use_avx2();

    if delta_y > 0 {
        for r in 0..move_rows {
            let src_off = (y0 + shift + r) * stride + x0;
            let dst_off = (y0 + r) * stride + x0;
            #[cfg(target_arch = "x86_64")]
            if use_vec {
                let vec_w = width & !7;
                let base = pixels.as_mut_ptr();
                // SAFETY: AVX2 verified; `src_off` and `dst_off` are on distinct
                // rows (`shift >= 1`) and both spans of `width` fit inside `pixels`.
                unsafe {
                    asm_x64::copy_u32_forward_avx2_asm(base.add(dst_off), base.add(src_off), vec_w);
                    for i in vec_w..width {
                        *base.add(dst_off + i) = *base.add(src_off + i);
                    }
                }
                continue;
            }
            pixels.copy_within(src_off..src_off + width, dst_off);
        }
    } else {
        for r in (0..move_rows).rev() {
            let src_off = (y0 + r) * stride + x0;
            let dst_off = (y0 + shift + r) * stride + x0;
            #[cfg(target_arch = "x86_64")]
            if use_vec {
                let vec_w = width & !7;
                let base = pixels.as_mut_ptr();
                // SAFETY: AVX2 verified; distinct rows (`shift >= 1`), spans fit in `pixels`.
                unsafe {
                    asm_x64::copy_u32_forward_avx2_asm(base.add(dst_off), base.add(src_off), vec_w);
                    for i in vec_w..width {
                        *base.add(dst_off + i) = *base.add(src_off + i);
                    }
                }
                continue;
            }
            pixels.copy_within(src_off..src_off + width, dst_off);
        }
    }
}

/// Cache-friendly vertical sliding box blur across `width x height` BGRA pixels.
/// Matches `(((sum + radius) as u64 * inv) >> 32) as u8` bit-for-bit.
pub fn box_blur_vertical(
    src: &[u32],
    src_stride: usize,
    dst: &mut [u32],
    dst_stride: usize,
    width: usize,
    height: usize,
    radius: usize,
) {
    if width == 0 || height == 0 {
        return;
    }
    let fits = |stride: usize, len: usize| {
        width <= stride
            && (height - 1)
                .checked_mul(stride)
                .and_then(|n| n.checked_add(width))
                .is_some_and(|n| n <= len)
    };
    assert!(fits(src_stride, src.len()) && fits(dst_stride, dst.len()));
    if radius == 0 {
        for y in 0..height {
            dst[y * dst_stride..y * dst_stride + width]
                .copy_from_slice(&src[y * src_stride..y * src_stride + width]);
        }
        return;
    }

    #[cfg(target_arch = "x86_64")]
    let done_x = if width >= 8 && radius <= 1024 && use_avx2() {
        let done_x = width & !7;
        let mut x = 0;
        while x < done_x {
            // SAFETY: AVX2 detected; `(height - 1) * stride + x + 8 <= len` for both slices.
            unsafe {
                asm_x64::box_blur_vertical_8cols_avx2_asm(
                    src.as_ptr().add(x),
                    src_stride,
                    dst.as_mut_ptr().add(x),
                    dst_stride,
                    height,
                    radius,
                );
            }
            x += 8;
        }
        done_x
    } else {
        0
    };
    #[cfg(not(target_arch = "x86_64"))]
    let done_x = 0;

    for x in done_x..width {
        scalar_box_blur_col(
            &src[x..],
            src_stride,
            &mut dst[x..],
            dst_stride,
            height,
            radius,
        );
    }
}

fn scalar_box_blur_col(
    src: &[u32],
    si: usize,
    dst: &mut [u32],
    di: usize,
    n: usize,
    r: usize,
) {
    let mut sum = [0u32; 4];
    let count = (r * 2 + 1) as u64;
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
    let div = |v: u32| -> u8 {
        if count <= 4095 {
            (((v + r32) as u64 * inv) >> 32) as u8
        } else {
            (((v + r32) as u64) / count) as u8
        }
    };
    for i in 0..r.min(n) {
        add(&mut sum, src[i * si]);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn divide_by_255_is_exact_after_rounding() {
        for n in 0u32..=255 * 255 {
            let t = n + 128;
            assert_eq!((n + 127) / 255, (t * 257) >> 16);
            assert_eq!((t * 257) >> 16, (t + (t >> 8)) >> 8);
        }
    }

    #[test]
    fn fill_solid_matches_scalar_with_guard_canaries_and_odd_lengths() {
        const GUARD: u32 = 0xCAFE_BABE;
        for len in 0..=145usize {
            for lead in [0usize, 1, 3, 7] {
                let trail = 5;
                let mut actual = vec![GUARD; lead + len + trail];
                let mut expected = actual.clone();
                let color = 0xFF00_0000 | ((len as u32).wrapping_mul(0x0103_070D) & 0x00FF_FFFF);
                fill_solid(&mut actual[lead..lead + len], color);
                expected[lead..lead + len].fill(color);
                assert_eq!(actual, expected, "fill_solid len={len} lead={lead}");
                assert!(actual[..lead].iter().all(|&v| v == GUARD));
                assert!(actual[lead + len..].iter().all(|&v| v == GUARD));
            }
        }
    }

    #[test]
    fn translucent_rows_produce_premultiplied_groups() {
        let mut row = [0u32; 37];
        overlay(&mut row, [255, 0, 0, 128]);
        assert_eq!(row, [0x80800000; 37]);
        composite(&mut row, &[0, 0, 255, 128].repeat(37));
        assert_eq!(row, [0xc0400080; 37]);
        let mut expected = row;
        overlay(&mut row, [0, 255, 0, 0]);
        composite(&mut row, &[211, 131, 77, 0].repeat(37));
        assert_eq!(row, expected);
        overlay(&mut expected, [255, 255, 255, 255]);
        assert_eq!(expected, [u32::MAX; 37]);
    }

    #[test]
    fn all_alpha_values_offsets_and_short_rows_match_portable_blend() {
        let mut seed = 5u32;
        let mut random = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed
        };
        for alpha in 0..=255 {
            for pad in 0..=8 {
                let n = (alpha as usize * 23 + pad * 41) % 267;
                let mut out = (0..n + pad + 8).map(|_| random()).collect::<Vec<_>>();
                let mut reference = out.clone();
                let rgba = [random() as u8, random() as u8, random() as u8, alpha];
                overlay(&mut out[pad..pad + n], rgba);
                for x in &mut reference[pad..pad + n] {
                    *x = blend(*x, rgba);
                }
                assert_eq!(out, reference);
                let src = (0..pad + n * 4)
                    .map(|_| (random() >> 24) as u8)
                    .collect::<Vec<_>>();
                composite(&mut out[pad..pad + n], &src[pad..]);
                for (x, c) in reference[pad..pad + n]
                    .iter_mut()
                    .zip(src[pad..].chunks_exact(4))
                {
                    *x = blend(*x, c.try_into().unwrap());
                }
                assert_eq!(out, reference);
            }
        }
    }

    #[test]
    fn composite_and_overlay_respect_guard_canaries_and_mixed_alpha_blocks() {
        const GUARD: u32 = 0xDEAD_BEEF;
        let mut seed = 0x1357_9BDFu32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed
        };
        for len in 0..=300usize {
            let lead = (len % 7) + 4;
            let trail = 4;
            let mut actual = vec![GUARD; lead + len + trail];
            for slot in &mut actual[lead..lead + len] {
                *slot = next();
            }
            let mut expected = actual.clone();
            let src_pad = len % 5;
            let mut src = vec![0xAAu8; src_pad + len * 4 + 3];
            for i in 0..len {
                let block_mode = (i / 8 + len) % 4;
                let a = match block_mode {
                    0 => 0u8,
                    1 => 255u8,
                    2 => [1, 127, 128, 254][i % 4],
                    _ => (next() >> 24) as u8,
                };
                let off = src_pad + i * 4;
                src[off] = (next() >> 24) as u8;
                src[off + 1] = (next() >> 24) as u8;
                src[off + 2] = (next() >> 24) as u8;
                src[off + 3] = a;
            }
            composite(
                &mut actual[lead..lead + len],
                &src[src_pad..src_pad + len * 4],
            );
            for (d, c) in expected[lead..lead + len]
                .iter_mut()
                .zip(src[src_pad..src_pad + len * 4].chunks_exact(4))
            {
                *d = blend(*d, c.try_into().unwrap());
            }
            assert_eq!(actual, expected, "composite mismatch for len={len}");
            assert!(actual[..lead].iter().all(|&v| v == GUARD));
            assert!(actual[lead + len..].iter().all(|&v| v == GUARD));

            let solid = [
                (next() >> 24) as u8,
                (next() >> 24) as u8,
                (next() >> 24) as u8,
                (len % 256) as u8,
            ];
            overlay(&mut actual[lead..lead + len], solid);
            for d in &mut expected[lead..lead + len] {
                *d = blend(*d, solid);
            }
            assert_eq!(actual, expected, "overlay mismatch for len={len}");
            assert!(actual[..lead].iter().all(|&v| v == GUARD));
            assert!(actual[lead + len..].iter().all(|&v| v == GUARD));
        }
    }

    #[test]
    fn composite_premul_matches_scalar_for_all_alphas_and_lengths() {
        const GUARD: u32 = 0x55AA_33CC;
        let mut seed = 0x2468_ACE1u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed
        };
        let premul = |r: u8, g: u8, b: u8, a: u8| -> u32 {
            let s = |v: u8| ((u32::from(v) * u32::from(a) + 127) / 255) as u8;
            u32::from_le_bytes([s(b), s(g), s(r), a])
        };
        for alpha in [0u8, 1, 64, 127, 128, 254, 255] {
            for len in [0usize, 1, 7, 8, 9, 15, 16, 17, 31, 32, 37, 64, 73] {
                let lead = (len % 5) + 2;
                let mut actual = vec![GUARD; lead + len + 2];
                let mut src = Vec::with_capacity(len);
                for i in 0..len {
                    let da = (next() >> 24) as u8;
                    actual[lead + i] = premul(
                        (next() >> 24) as u8,
                        (next() >> 24) as u8,
                        (next() >> 24) as u8,
                        da,
                    );
                    let sa = match (i / 8 + len) % 5 {
                        0 => 0,
                        1 => 255,
                        2 => [0, 1, 127, 128, 254, 255][i % 6],
                        3 => 0,
                        _ => (next() >> 24) as u8,
                    };
                    // Also test non-zero RGB with alpha==0 to prove zero-alpha guard
                    let px = if (i / 8 + len) % 5 == 3 && i % 2 == 1 {
                        0x0012_3456
                    } else {
                        premul(
                            (next() >> 24) as u8,
                            (next() >> 24) as u8,
                            (next() >> 24) as u8,
                            sa,
                        )
                    };
                    src.push(px);
                }
                let mut expected = actual.clone();
                for (d, &s) in expected[lead..lead + len].iter_mut().zip(&src) {
                    *d = over_premul(scale_premul(s, u32::from(alpha)), *d);
                }
                composite_premul(&mut actual[lead..lead + len], &src, alpha);
                assert_eq!(actual, expected, "premul mismatch alpha={alpha} len={len}");
            }
        }
    }

    #[test]
    fn scale_premul_row_matches_scalar_across_edges() {
        const GUARD: u32 = 0x9988_7766;
        let mut seed = 0x7654_3210u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed
        };
        for alpha in [0u8, 1, 127, 128, 254, 255] {
            for len in 0..=41usize {
                let lead = (len % 4) + 1;
                let mut actual = vec![GUARD; lead + len + 2];
                for slot in &mut actual[lead..lead + len] {
                    *slot = next();
                }
                let mut expected = actual.clone();
                for slot in &mut expected[lead..lead + len] {
                    *slot = scale_premul(*slot, u32::from(alpha));
                }
                scale_premul_row(&mut actual[lead..lead + len], alpha);
                assert_eq!(actual, expected, "scale_premul_row alpha={alpha} len={len}");
            }
        }
    }

    #[test]
    fn resampling_matches_scalar_at_ties_and_on_odd_rows() {
        let mut seed = 42u32;
        let mut random = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed
        };
        let top = (0..256 * 4)
            .map(|_| (random() >> 24) as u8)
            .collect::<Vec<_>>();
        let bottom = (0..256 * 4)
            .map(|_| (random() >> 24) as u8)
            .collect::<Vec<_>>();
        // Zero-length slice check
        resample(&mut [], &top, &bottom, &[], 0.5, 1.0);
        for n in 1..320 {
            let samples = (0..n)
                .map(|_| Sample {
                    left: random() as usize % 256,
                    right: random() as usize % 256,
                    mix: if n % 3 == 0 {
                        0.5
                    } else {
                        random() as f32 / u32::MAX as f32
                    },
                })
                .collect::<Vec<_>>();
            let mut expected = vec![0; n * 4];
            let mut actual = expected.clone();
            for ty in [0., 0.5, 1., random() as f32 / u32::MAX as f32] {
                let opacity = if n % 5 == 0 {
                    1.0
                } else {
                    random() as f32 / u32::MAX as f32
                };
                scalar_sample(&mut expected, &top, &bottom, &samples, ty, opacity);
                resample(&mut actual, &top, &bottom, &samples, ty, opacity);
                assert_eq!(expected, actual);
            }
        }
    }

    #[test]
    fn clipped_glyph_strides_are_exact_including_transparent_backdrops() {
        let mut mask = (0..=255).chain(0..=255).collect::<Vec<u8>>();
        // Inject an all-zero 16-byte island to exercise fast-skip branches too.
        mask[64..80].fill(0);
        for alpha in 0..=255 {
            for width in 0..=35 {
                let pitch = width + 3;
                let stride = width + 5;
                let mut actual = (0..stride * 10)
                    .map(|i| (i as u32).wrapping_mul(0x756234d3))
                    .collect::<Vec<_>>();
                let mut expected = actual.clone();
                let x = (alpha as usize + width) % 4;
                let begin = alpha as usize % 133;
                let rgba = [19, 223, 255, alpha];
                for y in 0..10 {
                    let start = x + y * stride;
                    let src = begin + y * pitch;
                    glyph_tail(
                        &mut expected[start..start + width],
                        &mask[src..src + width],
                        rgba,
                    );
                }
                glyph(
                    &mut actual[x..],
                    stride,
                    &mask[begin..],
                    pitch,
                    width,
                    10,
                    rgba,
                );
                assert_eq!(expected, actual, "width={width} alpha={alpha}");
            }
        }
    }

    #[test]
    fn glyph_repeat_row_matches_scalar_across_widths_and_alphas() {
        let mask_row: Vec<u8> = (0..64)
            .map(|i| match i {
                8..=15 | 24..=27 => 0,
                _ => ((i * 37) % 256) as u8,
            })
            .collect();
        for alpha in [0u8, 1, 127, 128, 254, 255] {
            for width in 0..=40 {
                let stride = width + 7;
                let height = 9;
                let mut actual: Vec<u32> = (0..stride * height)
                    .map(|i| (i as u32).wrapping_mul(0x9E37_79B9))
                    .collect();
                let mut expected = actual.clone();
                let rgba = [12, 34, 56, alpha];
                for y in 0..height {
                    glyph_tail(
                        &mut expected[y * stride..y * stride + width],
                        &mask_row[..width],
                        rgba,
                    );
                }
                glyph_repeat_row(&mut actual, stride, &mask_row, width, height, rgba);
                assert_eq!(actual, expected, "repeat width={width} alpha={alpha}");
            }
        }
    }

    #[test]
    fn shift_rows_and_shift_rect_rows_are_overlap_safe_for_all_strides_and_deltas() {
        const GUARD: u32 = 0xBEEF_CAFE;
        // Include narrow strides (< 32 pixels) to stress 128-byte overlap safety!
        for stride in [1usize, 3, 7, 8, 9, 15, 16, 17, 31, 32, 33, 65] {
            let total_h = 14;
            let y0 = 2;
            let h = 10;
            for delta_y in -(h as isize + 1)..=(h as isize + 1) {
                let mut actual = vec![GUARD; stride * total_h + 4];
                for y in 0..total_h {
                    for x in 0..stride {
                        actual[y * stride + x] = ((y as u32) << 16) | (x as u32) | 0xFF00_0000;
                    }
                }
                let mut expected = actual.clone();
                let shift = delta_y.unsigned_abs();
                if shift > 0 && shift < h {
                    let count = (h - shift) * stride;
                    if delta_y > 0 {
                        expected.copy_within((y0 + shift) * stride..(y0 + shift) * stride + count, y0 * stride);
                    } else {
                        expected.copy_within(y0 * stride..y0 * stride + count, (y0 + shift) * stride);
                    }
                }
                shift_rows(&mut actual, stride, y0, h, delta_y);
                assert_eq!(actual, expected, "shift_rows stride={stride} delta_y={delta_y}");
            }
        }

        // Sub-rectangle shifts with unaligned x0 and odd widths
        for &(stride, x0, width) in &[(40, 0, 40), (40, 3, 19), (40, 7, 33), (17, 1, 15), (9, 2, 0)] {
            let h = 12;
            for delta_y in [-12isize, -5, -1, 0, 1, 3, 11, 12] {
                let mut actual: Vec<u32> = (0..stride * h)
                    .map(|i| 0xFF00_0000 | (i as u32))
                    .collect();
                let mut expected = actual.clone();
                let shift = delta_y.unsigned_abs();
                if width > 0 && shift > 0 && shift < h - 2 {
                    let rows = (h - 2) - shift;
                    if delta_y > 0 {
                        for r in 0..rows {
                            let s = (1 + shift + r) * stride + x0;
                            let d = (1 + r) * stride + x0;
                            expected.copy_within(s..s + width, d);
                        }
                    } else {
                        for r in (0..rows).rev() {
                            let s = (1 + r) * stride + x0;
                            let d = (1 + shift + r) * stride + x0;
                            expected.copy_within(s..s + width, d);
                        }
                    }
                }
                shift_rect_rows(&mut actual, stride, x0, 1, width, h - 2, delta_y);
                assert_eq!(
                    actual, expected,
                    "shift_rect_rows stride={stride} x0={x0} w={width} dy={delta_y}"
                );
            }
        }
    }

    #[test]
    fn box_blur_vertical_matches_scalar_across_widths_heights_and_radii() {
        const GUARD: u32 = 0x1122_3344;
        let mut seed = 0xA5A5_5A5Au32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed
        };
        for width in [0usize, 1, 7, 8, 9, 15, 16, 23, 33] {
            for height in [1usize, 2, 5, 13, 21] {
                for radius in [0usize, 1, 2, 4, 9, 25] {
                    let src_stride = width + 3;
                    let dst_stride = width + 5;
                    let src: Vec<u32> = (0..src_stride * height).map(|_| next()).collect();
                    let mut actual = vec![GUARD; dst_stride * height + 4];
                    let mut expected = actual.clone();
                    box_blur_vertical(&src, src_stride, &mut actual, dst_stride, width, height, radius);
                    if radius == 0 {
                        for y in 0..height {
                            expected[y * dst_stride..y * dst_stride + width]
                                .copy_from_slice(&src[y * src_stride..y * src_stride + width]);
                        }
                    } else {
                        for x in 0..width {
                            scalar_box_blur_col(
                                &src[x..],
                                src_stride,
                                &mut expected[x..],
                                dst_stride,
                                height,
                                radius,
                            );
                        }
                    }
                    assert_eq!(
                        actual, expected,
                        "box_blur_vertical w={width} h={height} r={radius}"
                    );
                }
            }
        }
    }
}
