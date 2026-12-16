//! Canvas clipping regions are fixed in bitmap coordinates when clip() runs.
//! Rectangles need no bitmap. Other paths share the fill rasterizer, store a
//! coverage mask only inside their bounds, and share it across save/restore.
use super::{Canvas2dContext, Path};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Clip {
    bounds: [f32; 4],
    mask: Option<Arc<Mask>>,
}

#[derive(Debug)]
struct Mask {
    left: i32,
    top: i32,
    stride: usize,
    alpha: Vec<u8>,
}

fn intersect([l, t, r, b]: [f32; 4], [x0, y0, x1, y1]: [f32; 4]) -> [f32; 4] {
    [l.max(x0), t.max(y0), r.min(x1), b.min(y1)]
}

fn rectangle(paths: &[Path]) -> Option<[f32; 4]> {
    let [(points, _)] = paths else { return None };
    let [a, b, c, d] = points.as_slice() else {
        return None;
    };
    if !points.iter().all(|p| p.0.is_finite() && p.1.is_finite()) {
        return None;
    }
    ((a.1 == b.1 && b.0 == c.0 && c.1 == d.1 && d.0 == a.0)
        || (a.0 == b.0 && b.1 == c.1 && c.0 == d.0 && d.1 == a.1))
        .then(|| [a.0.min(c.0), a.1.min(c.1), a.0.max(c.0), a.1.max(c.1)])
}

impl Clip {
    #[inline]
    pub(super) fn coverage(&self, x: i32, y: i32) -> f32 {
        let [l, t, r, b] = self.bounds;
        let (px, py) = (x as f32, y as f32);
        let width = r.min(px + 1.) - l.max(px);
        let height = b.min(py + 1.) - t.max(py);
        if width <= 0. || height <= 0. {
            return 0.;
        }
        let rect = width * height;
        if let Some(mask) = &self.mask {
            let i = (y - mask.top) as usize * mask.stride + (x - mask.left) as usize;
            rect * f32::from(mask.alpha[i]) / 255.
        } else {
            rect
        }
    }
}

impl Canvas2dContext {
    pub(super) fn clip_bounds(&self) -> [i32; 4] {
        if let Some(clip) = &self.state.clip {
            let [l, t, r, b] = clip.bounds;
            [
                l.floor() as i32,
                t.floor() as i32,
                r.ceil() as i32,
                b.ceil() as i32,
            ]
        } else {
            [0, 0, self.surface.width as i32, self.surface.height as i32]
        }
    }

    pub fn clip(&mut self, even_odd: bool) {
        let paths = self.fill_paths();
        let prev = self.state.clip.get_or_insert_with(|| Clip {
            bounds: [
                0.,
                0.,
                self.surface.width as f32,
                self.surface.height as f32,
            ],
            mask: None,
        });
        if let Some(bounds) = rectangle(&paths) {
            prev.bounds = intersect(prev.bounds, bounds);
            return;
        }

        let mut limits = [
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ];
        for (points, _) in &paths {
            for &(x, y) in points {
                if x.is_finite() && y.is_finite() {
                    limits = [
                        limits[0].min(x),
                        limits[1].min(y),
                        limits[2].max(x),
                        limits[3].max(y),
                    ];
                }
            }
        }
        let [l, t, r, b] = intersect(prev.bounds, limits);
        if l >= r || t >= b {
            prev.bounds = [0.; 4];
            prev.mask = None;
            return;
        }
        let left = l.floor() as i32;
        let top = t.floor() as i32;
        let right = r.ceil() as i32;
        let bottom = b.ceil() as i32;
        let limits = [left, top, right, bottom];
        let stride = (right - left) as usize;
        let mut alpha = vec![0; stride * (bottom - top) as usize];
        Self::rasterize_polygons(&paths, limits, even_odd, |x, y, coverage| {
            let i = (y - top) as usize * stride + (x - left) as usize;
            alpha[i] = (255. * coverage * prev.coverage(x, y)).round() as u8;
        });
        prev.bounds = limits.map(|v| v as f32);
        prev.mask = Some(Arc::new(Mask {
            left,
            top,
            stride,
            alpha,
        }));
    }
}
