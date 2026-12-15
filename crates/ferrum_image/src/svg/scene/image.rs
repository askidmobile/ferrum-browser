//! SVG `<image>` element rasterization for embedded `data:` URIs.
//!
//! External network/file URLs are intentionally never fetched during image decoding.

use super::*;
use std::cell::Cell;

const MAX_NESTED_SVG_IMAGE_DEPTH: u32 = 4;
const MAX_DATA_URI_BYTES: usize = 16 * 1024 * 1024;

thread_local! {
    static NESTED_IMAGE_DEPTH: Cell<u32> = const { Cell::new(0) };
}

struct DepthGuard;

impl Drop for DepthGuard {
    fn drop(&mut self) {
        NESTED_IMAGE_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

fn decode_data_uri(uri: &str) -> Option<Vec<u8>> {
    let rest = uri
        .get(..5)
        .filter(|prefix| prefix.eq_ignore_ascii_case("data:"))
        .map(|_| &uri[5..])?;
    let (meta, payload) = rest.split_once(',')?;
    if payload.len() > MAX_DATA_URI_BYTES {
        return None;
    }
    let is_base64 = meta
        .split(';')
        .any(|part| part.trim().eq_ignore_ascii_case("base64"));

    let bytes = if is_base64 {
        if payload.contains('%') {
            let unescaped = ferrum_net::url::percent_decode(payload);
            let s = std::str::from_utf8(&unescaped).ok()?;
            ferrum_net::base64::decode(s).ok()?
        } else {
            ferrum_net::base64::decode(payload).ok()?
        }
    } else {
        ferrum_net::url::percent_decode(payload)
    };

    if bytes.len() < 4 || bytes.len() > MAX_DATA_URI_BYTES {
        return None;
    }
    Some(bytes)
}

impl Scene {
    pub(super) fn image(&self, e: &Element, state: &SvgStyle, dst: &mut RgbaImage, b: &mut Budget) {
        let Some(href) = e.raw_href() else {
            return;
        };
        let depth = NESTED_IMAGE_DEPTH.with(|d| d.get());
        if depth >= MAX_NESTED_SVG_IMAGE_DEPTH {
            return;
        }
        let Some(bytes) = decode_data_uri(href) else {
            return;
        };

        NESTED_IMAGE_DEPTH.with(|d| d.set(depth + 1));
        let _guard = DepthGuard;
        let Ok(img) = crate::decode_image(&bytes) else {
            return;
        };
        if img.width == 0 || img.height == 0 {
            return;
        }

        let (vw, vh) = state.viewport;
        let x = e.length("x", vw, 0.);
        let y = e.length("y", vh, 0.);
        let attr_w = e.attr("width").and_then(|s| size(s, vw));
        let attr_h = e.attr("height").and_then(|s| size(s, vh));
        let sw = img.width as f32;
        let sh = img.height as f32;
        let (w, h) = match (attr_w, attr_h) {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) => (w, w * (sh / sw)),
            (None, Some(h)) => (h * (sw / sh), h),
            (None, None) => (sw, sh),
        };
        if w <= 0. || h <= 0. || !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite()
        {
            return;
        }

        let box_xf = state.transform.translated(x, y);
        let img_xf = box_xf.then(geometry::viewport(e, [0., 0., sw, sh], w, h));
        let (Some(inv_box), Some(inv_img)) = (box_xf.inverse(), img_xf.inverse()) else {
            return;
        };

        let corners = [
            box_xf.apply(0., 0.),
            box_xf.apply(w, 0.),
            box_xf.apply(w, h),
            box_xf.apply(0., h),
        ];
        if corners.iter().any(|&(cx, cy)| !cx.is_finite() || !cy.is_finite()) {
            return;
        }
        let min_x = corners.iter().fold(f32::INFINITY, |a, &(cx, _)| a.min(cx));
        let min_y = corners.iter().fold(f32::INFINITY, |a, &(_, cy)| a.min(cy));
        let max_x = corners
            .iter()
            .fold(f32::NEG_INFINITY, |a, &(cx, _)| a.max(cx));
        let max_y = corners
            .iter()
            .fold(f32::NEG_INFINITY, |a, &(_, cy)| a.max(cy));

        let x0 = (min_x.floor() as i32).max(0);
        let y0 = (min_y.floor() as i32).max(0);
        let x1 = (max_x.ceil() as i32).min(dst.width as i32);
        let y1 = (max_y.ceil() as i32).min(dst.height as i32);
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        let area = ((x1 - x0) as usize).saturating_mul((y1 - y0) as usize);
        if !b.spend(area) {
            return;
        }

        let inv_sw = 1.0 / sw;
        let inv_sh = 1.0 / sh;
        for iy in y0..y1 {
            let py = iy as f32 + 0.5;
            for ix in x0..x1 {
                let px = ix as f32 + 0.5;
                let (bx, by) = inv_box.apply(px, py);
                if bx < 0. || bx >= w || by < 0. || by >= h {
                    continue;
                }
                let (sx, sy) = inv_img.apply(px, py);
                if sx < 0. || sx >= sw || sy < 0. || sy >= sh {
                    continue;
                }
                let rgba = img.sample_bilinear(sx * inv_sw, sy * inv_sh);
                if rgba[3] != 0 {
                    blend_pixel(dst, ix, iy, rgba, 1.0);
                }
            }
        }
    }
}
