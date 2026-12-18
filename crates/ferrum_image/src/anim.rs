//! Shared canvas composition and OOM-safe buffer helpers for multi-frame
//! animated image decoders (GIF, WebP, APNG).

use crate::RgbaImage;

/// Clamps legacy 0–10ms animation delays to 100ms per Chromium/Firefox/Safari
/// browser convention so animations never busy-spin on 0ms frames.
#[inline]
pub(crate) fn clamp_frame_delay_ms(delay_ms: u32) -> u32 {
    if delay_ms <= 10 { 100 } else { delay_ms }
}

/// Porter-Duff Source-Over alpha compositing on unpremultiplied 8-bit `[R, G, B, A]`.
#[inline]
pub(crate) fn blend_over(dst: [u8; 4], src: [u8; 4]) -> [u8; 4] {
    let sa = src[3] as u32;
    if sa == 255 {
        return src;
    }
    if sa == 0 {
        return dst;
    }
    let da = dst[3] as u32;
    if da == 0 {
        return src;
    }
    let inv_sa = 255 - sa;
    let src_w = sa * 255;
    let dst_w = da * inv_sa;
    let out_a_255 = src_w + dst_w;
    let out_a = ((out_a_255 + 127) / 255).min(255) as u8;
    let half = out_a_255 / 2;
    let r = (((src[0] as u32) * src_w + (dst[0] as u32) * dst_w + half) / out_a_255).min(255) as u8;
    let g = (((src[1] as u32) * src_w + (dst[1] as u32) * dst_w + half) / out_a_255).min(255) as u8;
    let b = (((src[2] as u32) * src_w + (dst[2] as u32) * dst_w + half) / out_a_255).min(255) as u8;
    [r, g, b, out_a]
}

#[inline]
fn clipped_rect(
    canvas_w: u32,
    canvas_h: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
) -> Option<(usize, usize, usize, usize)> {
    if x >= canvas_w || y >= canvas_h || w == 0 || h == 0 {
        return None;
    }
    let x1 = x.saturating_add(w).min(canvas_w);
    let y1 = y.saturating_add(h).min(canvas_h);
    let rw = (x1 - x) as usize;
    let rh = (y1 - y) as usize;
    if rw == 0 || rh == 0 {
        None
    } else {
        Some((x as usize, y as usize, rw, rh))
    }
}

/// Fills `[x..x+w, y..y+h]` (clipped to `canvas`) with `rgba`.
pub(crate) fn fill_rect(canvas: &mut RgbaImage, x: u32, y: u32, w: u32, h: u32, rgba: [u8; 4]) {
    let Some((x0, y0, rw, rh)) = clipped_rect(canvas.width, canvas.height, x, y, w, h) else {
        return;
    };
    let stride = canvas.width as usize * 4;
    let is_zero = rgba == [0, 0, 0, 0];
    for row in 0..rh {
        let start = (y0 + row) * stride + x0 * 4;
        let end = start + rw * 4;
        if is_zero {
            canvas.data[start..end].fill(0);
        } else {
            for px in canvas.data[start..end].chunks_exact_mut(4) {
                px.copy_from_slice(&rgba);
            }
        }
    }
}

/// Snapshot of a clipped sub-rectangle of the animation canvas for `Dispose::Previous`.
pub(crate) struct SavedSubrect {
    x0: usize,
    y0: usize,
    rw: usize,
    rh: usize,
    pixels: Vec<u8>,
}

/// Captures `[x..x+w, y..y+h]` from `canvas` using fallible allocation.
pub(crate) fn save_subrect(
    canvas: &RgbaImage,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
) -> Result<Option<SavedSubrect>, String> {
    let Some((x0, y0, rw, rh)) = clipped_rect(canvas.width, canvas.height, x, y, w, h) else {
        return Ok(None);
    };
    let byte_len = rw
        .checked_mul(rh)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| String::from("Animation sub-rectangle byte size overflow"))?;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(byte_len)
        .map_err(|_| String::from("Animation sub-rectangle allocation failed"))?;
    let stride = canvas.width as usize * 4;
    for row in 0..rh {
        let start = (y0 + row) * stride + x0 * 4;
        pixels.extend_from_slice(&canvas.data[start..start + rw * 4]);
    }
    Ok(Some(SavedSubrect {
        x0,
        y0,
        rw,
        rh,
        pixels,
    }))
}

/// Restores a previously saved sub-rectangle back onto `canvas`.
pub(crate) fn restore_subrect(canvas: &mut RgbaImage, saved: &SavedSubrect) {
    let stride = canvas.width as usize * 4;
    let row_bytes = saved.rw * 4;
    for row in 0..saved.rh {
        let dst_start = (saved.y0 + row) * stride + saved.x0 * 4;
        let src_start = row * row_bytes;
        canvas.data[dst_start..dst_start + row_bytes]
            .copy_from_slice(&saved.pixels[src_start..src_start + row_bytes]);
    }
}

/// Composites `src` onto `canvas` at `(x, y)` clipped to `(clip_w, clip_h)` and canvas bounds.
pub(crate) fn composite_subrect(
    canvas: &mut RgbaImage,
    src: &RgbaImage,
    x: u32,
    y: u32,
    clip_w: u32,
    clip_h: u32,
    alpha_blend: bool,
) {
    let copy_w = src.width.min(clip_w);
    let copy_h = src.height.min(clip_h);
    let Some((x0, y0, rw, rh)) = clipped_rect(canvas.width, canvas.height, x, y, copy_w, copy_h)
    else {
        return;
    };
    let src_stride = src.width as usize * 4;
    let dst_stride = canvas.width as usize * 4;
    for row in 0..rh {
        let s_row = row * src_stride;
        let d_row = (y0 + row) * dst_stride + x0 * 4;
        if !alpha_blend {
            canvas.data[d_row..d_row + rw * 4].copy_from_slice(&src.data[s_row..s_row + rw * 4]);
        } else {
            for col in 0..rw {
                let si = s_row + col * 4;
                let di = d_row + col * 4;
                let sp = [
                    src.data[si],
                    src.data[si + 1],
                    src.data[si + 2],
                    src.data[si + 3],
                ];
                let dp = [
                    canvas.data[di],
                    canvas.data[di + 1],
                    canvas.data[di + 2],
                    canvas.data[di + 3],
                ];
                canvas.data[di..di + 4].copy_from_slice(&blend_over(dp, sp));
            }
        }
    }
}
