//! Scratch-built 2D SDF vector rasterizer, TrueType font engine, and Canvas 2D context.

pub mod canvas;
pub mod canvas2d;
pub mod fallback_font;
pub mod text;
pub mod ttf;
mod woff;

pub use canvas::{pack_bgra, ClipRect, PaintDisplayList, Painter};
pub use canvas2d::{Canvas2dContext, CompositeOperation, PaintStyle};
pub use text::{FontSystem, GenericFamily};
pub use ttf::{RasterizedGlyph, TrueTypeFont, TtfError};

/// Axis-aligned damage rectangle in painter/viewport pixel coordinates.
/// Kept in `f32` so fractional CSS-pixel edges and anti-aliasing padding are
/// preserved when merging partial-paint regions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DamageRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl DamageRect {
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self { x, y, width, height }
    }

    #[inline]
    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    #[inline]
    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    #[inline]
    pub fn area(&self) -> f64 {
        (self.width.max(0.0) as f64) * (self.height.max(0.0) as f64)
    }
}

/// Area slack (in squared pixels) allowed when coalescing touching dirty
/// rectangles. Refuses to merge L-shaped pairs (for example a top navbar and
/// a left sidebar) whose bounding box would repaint a huge untouched area.
pub const DAMAGE_MERGE_AREA_SLACK: f64 = 16_384.0;

/// Coalesces overlapping or near-adjacent damage rectangles to reduce the
/// number of clipped partial-paint passes. The returned rectangles cover the
/// union of the input; merging is skipped when the bounding-box inflation
/// exceeds [`DAMAGE_MERGE_AREA_SLACK`].
pub fn merge_damage_rects(mut rects: Vec<DamageRect>) -> Vec<DamageRect> {
    let mut merged: Vec<DamageRect> = Vec::with_capacity(rects.len());
    while let Some(mut cur) = rects.pop() {
        let mut changed = true;
        while changed {
            changed = false;
            let mut i = 0;
            while i < merged.len() {
                let r = merged[i];
                let overlaps = cur.x <= r.right() + 2.0
                    && cur.right() >= r.x - 2.0
                    && cur.y <= r.bottom() + 2.0
                    && cur.bottom() >= r.y - 2.0;
                if overlaps {
                    let nx0 = cur.x.min(r.x);
                    let ny0 = cur.y.min(r.y);
                    let nx1 = cur.right().max(r.right());
                    let ny1 = cur.bottom().max(r.bottom());
                    let union_area = ((nx1 - nx0).max(0.0) as f64) * ((ny1 - ny0).max(0.0) as f64);
                    if union_area <= cur.area() + r.area() + DAMAGE_MERGE_AREA_SLACK {
                        cur = DamageRect::new(nx0, ny0, nx1 - nx0, ny1 - ny0);
                        merged.swap_remove(i);
                        changed = true;
                        continue;
                    }
                }
                i += 1;
            }
        }
        merged.push(cur);
    }
    merged
}

/// Projects damage rectangles onto viewport row spans `[y0, y1)`, merging
/// overlapping/nearby rows and capping the result at four spans (merging the
/// smallest gap) so present uploads stay bounded.
pub fn damage_row_spans(rects: &[DamageRect], vp_y: i32, vp_h: i32) -> Vec<(u32, u32)> {
    let h = vp_h.max(0) as u32;
    let mut spans: Vec<(u32, u32)> = rects
        .iter()
        .filter_map(|r| {
            let y0 = ((r.y.floor() as i32) - vp_y).clamp(0, vp_h) as u32;
            let y1 = ((r.bottom().ceil() as i32) - vp_y).clamp(0, vp_h) as u32;
            (y1 > y0 && y1 <= h).then_some((y0, y1))
        })
        .collect();
    if spans.is_empty() {
        return spans;
    }
    spans.sort_unstable_by_key(|s| s.0);
    let mut merged: Vec<(u32, u32)> = Vec::with_capacity(spans.len());
    for (y0, y1) in spans {
        if let Some(last) = merged.last_mut()
            && y0 <= last.1.saturating_add(4)
        {
            last.1 = last.1.max(y1);
        } else {
            merged.push((y0, y1));
        }
    }
    while merged.len() > 4 {
        let mut best_idx = 0;
        let mut best_gap = u32::MAX;
        for i in 0..merged.len() - 1 {
            let gap = merged[i + 1].0.saturating_sub(merged[i].1);
            if gap < best_gap {
                best_gap = gap;
                best_idx = i;
            }
        }
        merged[best_idx].1 = merged[best_idx + 1].1;
        merged.remove(best_idx + 1);
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_truetype_latin_and_cyrillic_rasterization_and_canvas() {
        let mut fonts = FontSystem::new();
        let w_lat = fonts.measure_text("Ferrum Browser x64", "Segoe UI", 18.0, 700, false, 0.0);
        let w_cyr = fonts.measure_text("Привет, Йё!", "Segoe UI", 18.0, 400, false, 0.0);
        assert!(w_lat > 50.0);
        assert!(w_cyr > 40.0);

        // Verify compound Cyrillic glyph `й` rasterizes non-empty bitmap
        let g_yi = fonts.get_glyph('й', "Segoe UI", 24.0, 400, false);
        assert!(g_yi.width > 0 && g_yi.height > 0);
        assert!(g_yi.bitmap.iter().any(|&a| a > 128));

        let mut painter = Painter::new(200, 100);
        painter.clear([24, 24, 27, 255]);
        painter.fill_rounded_rect(10.0, 10.0, 180.0, 60.0, [12.0; 4], [59, 130, 246, 255]);
        painter.draw_text(
            &mut fonts,
            20.0,
            45.0,
            "Привет Ferrum!",
            "Segoe UI",
            18.0,
            600,
            false,
            0.0,
            [255, 255, 255, 255],
        );

        let mut c2d = Canvas2dContext::new(64, 64);
        c2d.state.fill_style = PaintStyle::Solid([255, 64, 64, 255]);
        c2d.begin_path();
        c2d.arc(32.0, 32.0, 20.0, 0.0, std::f32::consts::TAU, false);
        c2d.fill();
        assert_eq!(c2d.surface.get_pixel(32, 32), [255, 64, 64, 255]);
    }

    #[test]
    fn damage_rects_merge_adjacent_but_never_inflate_l_shapes() {
        // L-shaped top bar + left sidebar: union covers 300*230 while the
        // parts cover only 15_000 px²; merging would waste ~54_000 px.
        let top = DamageRect::new(0.0, 0.0, 300.0, 30.0);
        let side = DamageRect::new(0.0, 28.0, 30.0, 202.0);
        let merged = merge_damage_rects(vec![top, side]);
        assert_eq!(merged.len(), 2, "L-shaped pair must not merge into a huge box");

        let a = DamageRect::new(10.0, 10.0, 20.0, 20.0);
        let b = DamageRect::new(29.0, 12.0, 20.0, 10.0);
        let merged = merge_damage_rects(vec![a, b]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0], DamageRect::new(10.0, 10.0, 39.0, 20.0));
        for p in [a, b] {
            assert!(merged[0].x <= p.x && merged[0].right() >= p.right());
            assert!(merged[0].y <= p.y && merged[0].bottom() >= p.bottom());
        }
    }

    #[test]
    fn damage_row_spans_clamp_merge_and_stay_within_four_spans() {
        let rects = [
            DamageRect::new(0.0, -10.0, 50.0, 15.0),
            DamageRect::new(0.0, 20.0, 50.0, 10.0),
            DamageRect::new(0.0, 26.0, 50.0, 10.0),
            DamageRect::new(0.0, 40.0, 50.0, 10.0),
            DamageRect::new(0.0, 60.0, 50.0, 10.0),
            DamageRect::new(0.0, 80.0, 50.0, 10.0),
            DamageRect::new(0.0, 1000.0, 50.0, 10.0),
        ];
        let spans = damage_row_spans(&rects, 0, 120);
        assert!(spans.len() <= 4, "row spans must be capped, got {spans:?}");
        assert_eq!(spans.first().map(|s| s.0), Some(0));
        // Every visible source row is covered by some output span.
        for r in &rects {
            let y0 = (r.y.floor() as i32).clamp(0, 120) as u32;
            let y1 = (r.bottom().ceil() as i32).clamp(0, 120) as u32;
            for row in y0..y1 {
                assert!(
                    spans.iter().any(|&(a, b)| a <= row && row < b),
                    "row {row} dropped from spans {spans:?}"
                );
            }
        }
    }
}
