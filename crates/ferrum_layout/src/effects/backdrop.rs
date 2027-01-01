//! `backdrop-filter`: sample the already-painted pixels behind an element's
//! border box, apply the filter chain and composite the result back, clipped
//! to the border box and its rounded corners.
use super::{filter, over, scale};
use ferrum_css::effects::{Effect, Filters};
use ferrum_render::{Painter, canvas::RoundedClip};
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
        let pad = ((extent(&params.filters) * zoom).ceil() as i32 + 2).max(0);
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
