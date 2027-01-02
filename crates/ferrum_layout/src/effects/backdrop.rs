//! `backdrop-filter`: sample the already-painted pixels behind an element's
//! border box, apply the filter chain and composite the result back, clipped
//! to the border box and its rounded corners.
use super::{filter, over, scale, surface};
use ferrum_css::effects::{Effect, Filters};
use ferrum_css::matrix::Affine;
use ferrum_render::{ClipRect, Painter, canvas::RoundedClip};
use std::sync::Arc;

/// Conservative kernel reach of a filter list in CSS pixels. Used to expand
/// the sampled backdrop rectangle so blur/drop-shadow see real neighbours.
fn extent(filters: &[Effect]) -> f32 {
    filters
        .iter()
        .map(|f| match *f {
            Effect::Shadow { x, y, sigma, .. } => x.abs().max(y.abs()) + 3. * sigma + 2.,
            Effect::Blur(sigma) => 3. * sigma + 2.,
            _ => 0.,
        })
        .sum()
}

struct Params {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radii: [f32; 4],
    filters: Filters,
    zoom: f32,
}

/// Conservative vertical/horizontal sampling padding in device pixels.
pub(crate) fn pad_px(filters: &Filters, zoom: f32) -> i32 {
    ((extent(filters) * zoom.max(0.1)).ceil() as i32 + 2).max(0)
}

/// Conservative vertical band halo in parent device pixels for a transformed
/// backdrop filter whose local surface maps through `forward`.
pub(crate) fn transformed_pad_px(filters: &Filters, zoom: f32, forward: Affine) -> i32 {
    let scale_y = forward.b.abs() + forward.d.abs();
    ((pad_px(filters, zoom) as f32) * scale_y).ceil() as i32 + 2
}

#[inline]
fn sample_clipped(p: &Painter, sclip: ClipRect, x: f32, y: f32) -> u32 {
    if !(x > (sclip.x0 - 1) as f32
        && y > (sclip.y0 - 1) as f32
        && x < sclip.x1 as f32
        && y < sclip.y1 as f32)
    {
        return 0;
    }
    let u = x.floor() as i32;
    let v = y.floor() as i32;
    let tx = ((x - u as f32) * 256.).round() as u32;
    let ty = ((y - v as f32) * 256.).round() as u32;
    let get = |a: i32, b: i32| {
        if a >= sclip.x0 && a < sclip.x1 && b >= sclip.y0 && b < sclip.y1 {
            p.pixels[p.row_offset(b) + a as usize]
        } else {
            0
        }
    };
    let tl = get(u, v);
    if tx == 0 && ty == 0 {
        return tl;
    }
    surface::lerp(
        surface::lerp(tl, get(u + 1, v), tx),
        surface::lerp(get(u, v + 1), get(u + 1, v + 1), tx),
        ty,
    )
}

/// Samples the parent backdrop from `src_painter` through `forward` (which maps
/// local surface pixels to parent device pixels), applies `filters` in the
/// element's untransformed coordinate space, clips to the local border box and
/// its radii, and composites into `dst_painter` shifted by `dst_offset`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_transformed(
    src_painter: &Painter,
    dst_painter: &mut Painter,
    dst_offset: (i32, i32),
    forward: Affine,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radii: [f32; 4],
    filters: &Filters,
    zoom: f32,
) {
    if w <= 0. || h <= 0. || filters.is_empty() {
        return;
    }
    let sclip = src_painter.current_clip();
    let dclip = dst_painter.current_clip();
    if sclip.is_empty() || dclip.is_empty() {
        return;
    }
    let z = zoom.max(0.1);
    let tx0 = (x.floor() as i32).max(dclip.x0 - dst_offset.0);
    let ty0 = (y.floor() as i32).max(dclip.y0 - dst_offset.1);
    let tx1 = ((x + w).ceil() as i32).min(dclip.x1 - dst_offset.0);
    let ty1 = ((y + h).ceil() as i32).min(dclip.y1 - dst_offset.1);
    if tx1 <= tx0 || ty1 <= ty0 {
        return;
    }
    let pad = pad_px(filters, z);
    let sx0 = tx0.saturating_sub(pad);
    let sy0 = ty0.saturating_sub(pad);
    let sx1 = tx1.saturating_add(pad);
    let sy1 = ty1.saturating_add(pad);
    let bw = (sx1 - sx0) as usize;
    let bh = (sy1 - sy0) as usize;
    let len = bw.saturating_mul(bh);
    if len == 0 || len > (16 << 20) {
        return;
    }
    let mut buf = vec![0u32; len];
    for py in sy0..sy1 {
        let fy = py as f32 + 0.5;
        let row = (py - sy0) as usize * bw;
        for px in sx0..sx1 {
            let (sx, sy) = forward.point(px as f32 + 0.5, fy);
            buf[row + (px - sx0) as usize] = sample_clipped(src_painter, sclip, sx - 0.5, sy - 0.5);
        }
    }
    filter::apply(&mut buf, bw, bw, filters, z);
    let shape = RoundedClip::new(x, y, w, h, radii);
    for py in ty0..ty1 {
        let dst_row = dst_painter.row_offset(py + dst_offset.1);
        let fy = py as f32 + 0.5;
        let src_row = (py - sy0) as usize * bw;
        for px in tx0..tx1 {
            let fx = px as f32 + 0.5;
            let cov = shape.coverage(fx, fy);
            if cov <= 0. {
                continue;
            }
            let (psx, psy) = forward.point(fx, fy);
            let cov = cov.min(src_painter.clip_coverage(psx, psy));
            if cov <= 0. {
                continue;
            }
            let src = buf[src_row + (px - sx0) as usize];
            if src == 0 {
                continue;
            }
            let src = if cov < 1. {
                scale(src, (cov * 255.).round() as u32)
            } else {
                src
            };
            let idx = dst_row + (px + dst_offset.0) as usize;
            let dst = dst_painter.pixels[idx];
            dst_painter.pixels[idx] = over(src, dst);
        }
    }
}

/// Applies `filters` to the backdrop behind `(x, y, w, h)` in device pixels.
/// Works both on live surfaces and while recording a display list (the
/// command is replayed against the band pixels, which already contain every
/// command painted before the element's content).
pub(crate) fn apply(
    painter: &mut Painter,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radii: [f32; 4],
    filters: &Filters,
    zoom: f32,
) {
    if w <= 0. || h <= 0. || filters.is_empty() {
        return;
    }
    let zoom = zoom.max(0.1);
    let params = Params {
        x,
        y,
        w,
        h,
        radii,
        filters: Arc::clone(filters),
        zoom,
    };
    if painter.is_recording() {
        let clip = painter.current_clip();
        let pad = pad_px(&params.filters, zoom);
        let y0 = ((y - pad as f32).floor() as i32).max(clip.y0);
        let y1 = ((y + h + pad as f32).ceil() as i32).min(clip.y1);
        if y1 <= y0 {
            return;
        }
        let params = Arc::new(params);
        painter.record_custom_with_halo(y0, y1, pad, move |p, _band_y0, _band_y1| {
            apply_pixels(p, &params);
        });
        return;
    }
    apply_pixels(painter, &params);
}

/// Samples the filtered backdrop behind `(x, y, w, h)` from `src_painter` and
/// composites it into `dst_painter` shifted by `dst_offset` so an enclosing
/// group's `opacity`/`mask`/`clip-path` also affects the backdrop contribution.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_region(
    src_painter: &Painter,
    dst_painter: &mut Painter,
    dst_offset: (i32, i32),
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radii: [f32; 4],
    filters: &Filters,
    zoom: f32,
) {
    if w <= 0. || h <= 0. || filters.is_empty() {
        return;
    }
    let q = Params {
        x,
        y,
        w,
        h,
        radii,
        filters: Arc::clone(filters),
        zoom: zoom.max(0.1),
    };
    let sclip = src_painter.current_clip();
    let dclip = dst_painter.current_clip();
    if sclip.is_empty() || dclip.is_empty() {
        return;
    }
    let z = q.zoom;
    let tx0 = (q.x.floor() as i32)
        .max(sclip.x0)
        .max(dclip.x0 - dst_offset.0);
    let ty0 = (q.y.floor() as i32)
        .max(sclip.y0)
        .max(dclip.y0 - dst_offset.1);
    let tx1 = ((q.x + q.w).ceil() as i32)
        .min(sclip.x1)
        .min(dclip.x1 - dst_offset.0);
    let ty1 = ((q.y + q.h).ceil() as i32)
        .min(sclip.y1)
        .min(dclip.y1 - dst_offset.1);
    if tx1 <= tx0 || ty1 <= ty0 {
        return;
    }
    let pad = pad_px(&q.filters, z);
    let sx0 = tx0.saturating_sub(pad).max(sclip.x0);
    let sy0 = ty0.saturating_sub(pad).max(sclip.y0);
    let sx1 = tx1.saturating_add(pad).min(sclip.x1);
    let sy1 = ty1.saturating_add(pad).min(sclip.y1);
    let bw = (sx1 - sx0) as usize;
    let bh = (sy1 - sy0) as usize;
    let len = bw.saturating_mul(bh);
    if len == 0 || len > (16 << 20) {
        return;
    }
    let mut buf = vec![0u32; len];
    for py in sy0..sy1 {
        let row = src_painter.row_offset(py);
        let copy_x0 = sx0.max(sclip.x0);
        let copy_x1 = sx1.min(sclip.x1);
        if copy_x1 > copy_x0 {
            let dst = (py - sy0) as usize * bw + (copy_x0 - sx0) as usize;
            let src = row + copy_x0 as usize;
            let n = (copy_x1 - copy_x0) as usize;
            buf[dst..dst + n].copy_from_slice(&src_painter.pixels[src..src + n]);
        }
    }
    filter::apply(&mut buf, bw, bw, &q.filters, z);
    let shape = RoundedClip::new(q.x, q.y, q.w, q.h, q.radii);
    for py in ty0..ty1 {
        let dst_py = py + dst_offset.1;
        let dst_row = dst_painter.row_offset(dst_py);
        let fy = py as f32 + 0.5;
        let src_row = (py - sy0) as usize * bw;
        for px in tx0..tx1 {
            let fx = px as f32 + 0.5;
            let cov = shape.coverage(fx, fy).min(src_painter.clip_coverage(fx, fy));
            if cov <= 0. {
                continue;
            }
            let src = buf[src_row + (px - sx0) as usize];
            if src == 0 {
                continue;
            }
            let src = if cov < 1. {
                scale(src, (cov * 255.).round() as u32)
            } else {
                src
            };
            let idx = dst_row + (px + dst_offset.0) as usize;
            let dst = dst_painter.pixels[idx];
            dst_painter.pixels[idx] = over(src, dst);
        }
    }
}

fn apply_pixels(painter: &mut Painter, q: &Params) {
    let clip = painter.current_clip();
    if clip.is_empty() {
        return;
    }
    let z = q.zoom;
    let tx0 = (q.x.floor() as i32).max(clip.x0);
    let ty0 = (q.y.floor() as i32).max(clip.y0);
    let tx1 = ((q.x + q.w).ceil() as i32).min(clip.x1);
    let ty1 = ((q.y + q.h).ceil() as i32).min(clip.y1);
    if tx1 <= tx0 || ty1 <= ty0 {
        return;
    }
    let pad = ((extent(&q.filters) * z).ceil() as i32 + 2).max(0);
    let sx0 = tx0.saturating_sub(pad).max(clip.x0);
    let sy0 = ty0.saturating_sub(pad).max(clip.y0);
    let sx1 = tx1.saturating_add(pad).min(clip.x1);
    let sy1 = ty1.saturating_add(pad).min(clip.y1);
    let bw = (sx1 - sx0) as usize;
    let bh = (sy1 - sy0) as usize;
    let len = bw.saturating_mul(bh);
    if len == 0 || len > (16 << 20) {
        return;
    }
    let mut buf = vec![0u32; len];
    for py in sy0..sy1 {
        let row = painter.row_offset(py);
        let copy_x0 = sx0.max(clip.x0);
        let copy_x1 = sx1.min(clip.x1);
        if copy_x1 > copy_x0 {
            let dst = (py - sy0) as usize * bw + (copy_x0 - sx0) as usize;
            let src = row + copy_x0 as usize;
            let n = (copy_x1 - copy_x0) as usize;
            buf[dst..dst + n].copy_from_slice(&painter.pixels[src..src + n]);
        }
    }
    filter::apply(&mut buf, bw, bw, &q.filters, z);
    let shape = RoundedClip::new(q.x, q.y, q.w, q.h, q.radii);
    for py in ty0..ty1 {
        let dst_row = painter.row_offset(py);
        let fy = py as f32 + 0.5;
        let src_row = (py - sy0) as usize * bw;
        for px in tx0..tx1 {
            let fx = px as f32 + 0.5;
            let cov = shape.coverage(fx, fy).min(painter.clip_coverage(fx, fy));
            if cov <= 0. {
                continue;
            }
            let src = buf[src_row + (px - sx0) as usize];
            if src == 0 {
                continue;
            }
            let src = if cov < 1. {
                scale(src, (cov * 255.).round() as u32)
            } else {
                src
            };
            let idx = dst_row + px as usize;
            let dst = painter.pixels[idx];
            painter.pixels[idx] = over(src, dst);
        }
    }
}
