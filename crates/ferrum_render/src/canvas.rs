//! Fast 2D BGRA32 Framebuffer & SDF Vector Painter (`Painter`).
//!
//! Renders anti-aliased rounded rectangles, borders, soft box-shadows, linear gradients,
//! TrueType glyphs, SVG vector paths, and resampled RGBA images / WebGL surfaces.

use crate::text::FontSystem;
use crate::ttf::RasterizedGlyph;
use ferrum_image::svg::parse_svg_path;
use ferrum_image::{ImageResource, RgbaImage};
use std::cell::RefCell;
use std::collections::HashMap;
use std::f32::consts::PI;
use std::rc::Rc;
use std::sync::Arc;
mod gradient;

type ParsedSvgPath = Rc<[(Vec<(f32, f32)>, bool)]>;

thread_local! {
    static SVG_PATH_CACHE: RefCell<HashMap<String, ParsedSvgPath>> = RefCell::new(HashMap::new());
}

fn cached_svg_path(path_d: &str) -> ParsedSvgPath {
    if path_d.len() > 512 {
        return parse_svg_path(path_d).into();
    }
    SVG_PATH_CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        if let Some(hit) = map.get(path_d) {
            return Rc::clone(hit);
        }
        if map.len() >= 256 {
            map.clear();
        }
        let parsed: ParsedSvgPath = parse_svg_path(path_d).into();
        map.insert(path_d.to_owned(), Rc::clone(&parsed));
        parsed
    })
}

#[derive(Debug, Clone, Copy)]
pub struct ClipRect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl ClipRect {
    pub fn intersect(self, other: Self) -> Self {
        Self {
            x0: self.x0.max(other.x0),
            y0: self.y0.max(other.y0),
            x1: self.x1.min(other.x1),
            y1: self.y1.min(other.y1),
        }
    }

    #[inline]
    pub fn is_empty(self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }
}

/// A circular-corner clip in device pixels. Used both by the compositor and by
/// hit testing, which must agree about the transparent parts of rounded boxes.
#[derive(Clone, Copy, Debug)]
pub struct RoundedClip {
    center: (f32, f32),
    half: (f32, f32),
    radii: [f32; 4],
    max_radius: f32,
}

impl RoundedClip {
    pub fn new(x: f32, y: f32, w: f32, h: f32, radii: [f32; 4]) -> Self {
        let half = (0.5 * w, 0.5 * h);
        let radii = clamp_radii(radii, w, h);
        Self {
            center: (x + half.0, y + half.1),
            half,
            radii,
            max_radius: radii.into_iter().fold(0., f32::max),
        }
    }

    #[inline]
    pub fn contains(&self, x: f32, y: f32) -> bool {
        sdf_rounded_box(x - self.center.0, y - self.center.1, self.half.0, self.half.1, self.radii) <= 0.
    }

    #[inline]
    pub fn coverage(&self, x: f32, y: f32) -> f32 {
        let (dx, dy) = (x - self.center.0, y - self.center.1);
        let (hw, hh) = self.half;
        // Most pixels are in the rectangular interior.
        let (ex, ey) = (hw - dx.abs(), hh - dy.abs());
        if ex >= self.max_radius || ey >= self.max_radius {
            return (ex.min(ey) + 0.5).clamp(0., 1.);
        }
        (0.5 - sdf_rounded_box(dx, dy, hw, hh, self.radii)).clamp(0., 1.)
    }
}

/// A geometric clip shape in device pixels (rounded box, circle, or polygon).
/// Shared by both the compositor and hit testing so painted pixels and pointer
/// hit regions agree for `overflow: hidden` curves and CSS `clip-path` shapes.
#[derive(Clone, Debug)]
pub enum ClipShape {
    Rounded(RoundedClip),
    Circle { cx: f32, cy: f32, r: f32 },
    Polygon { evenodd: bool, points: Vec<(f32, f32)> },
}

fn point_in_polygon_nonzero(points: &[(f32, f32)], x: f32, y: f32) -> bool {
    if points.len() < 3 {
        return false;
    }
    let mut winding = 0i32;
    let n = points.len();
    for i in 0..n {
        let (x1, y1) = points[i];
        let (x2, y2) = points[(i + 1) % n];
        if y1 <= y {
            if y2 > y && (x2 - x1) * (y - y1) - (x - x1) * (y2 - y1) > 0.0 {
                winding += 1;
            }
        } else if y2 <= y && (x2 - x1) * (y - y1) - (x - x1) * (y2 - y1) < 0.0 {
            winding -= 1;
        }
    }
    winding != 0
}

fn point_in_polygon_evenodd(points: &[(f32, f32)], x: f32, y: f32) -> bool {
    if points.len() < 3 {
        return false;
    }
    let mut inside = false;
    let n = points.len();
    for i in 0..n {
        let (x1, y1) = points[i];
        let (x2, y2) = points[(i + 1) % n];
        if (y1 > y) != (y2 > y) {
            let ix = x1 + (y - y1) * (x2 - x1) / (y2 - y1);
            if x < ix {
                inside = !inside;
            }
        }
    }
    inside
}

fn point_in_polygon(points: &[(f32, f32)], x: f32, y: f32, evenodd: bool) -> bool {
    if evenodd {
        point_in_polygon_evenodd(points, x, y)
    } else {
        point_in_polygon_nonzero(points, x, y)
    }
}

fn polygon_coverage(points: &[(f32, f32)], x: f32, y: f32, evenodd: bool) -> f32 {
    if points.len() < 3 {
        return 0.0;
    }
    let inside = point_in_polygon(points, x, y, evenodd);
    let mut min_dist_sq = f32::INFINITY;
    let n = points.len();
    for i in 0..n {
        let (ax, ay) = points[i];
        let (bx, by) = points[(i + 1) % n];
        let (abx, aby) = (bx - ax, by - ay);
        let len_sq = abx * abx + aby * aby;
        let t = if len_sq > 1e-12 {
            (((x - ax) * abx + (y - ay) * aby) / len_sq).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let (px, py) = (ax + abx * t, ay + aby * t);
        let d_sq = (x - px) * (x - px) + (y - py) * (y - py);
        if d_sq < min_dist_sq {
            min_dist_sq = d_sq;
        }
    }
    let dist = min_dist_sq.sqrt();
    let signed = if inside { -dist } else { dist };
    (0.5 - signed).clamp(0.0, 1.0)
}

impl ClipShape {
    pub fn mapped(&self, vp_x: f32, vp_y: f32, scale: f32) -> Self {
        match self {
            Self::Rounded(rc) => Self::Rounded(RoundedClip {
                center: (vp_x + rc.center.0 * scale, vp_y + rc.center.1 * scale),
                half: (rc.half.0 * scale, rc.half.1 * scale),
                radii: rc.radii.map(|v| v * scale),
                max_radius: rc.max_radius * scale,
            }),
            Self::Circle { cx, cy, r } => Self::Circle {
                cx: vp_x + cx * scale,
                cy: vp_y + cy * scale,
                r: r * scale,
            },
            Self::Polygon { evenodd, points } => Self::Polygon {
                evenodd: *evenodd,
                points: points
                    .iter()
                    .map(|&(x, y)| (vp_x + x * scale, vp_y + y * scale))
                    .collect(),
            },
        }
    }

    #[inline]
    pub fn contains(&self, x: f32, y: f32) -> bool {
        match self {
            Self::Rounded(rc) => rc.contains(x, y),
            Self::Circle { cx, cy, r } => {
                if *r <= 0.0 {
                    return false;
                }
                let (dx, dy) = (x - cx, y - cy);
                dx * dx + dy * dy <= r * r
            }
            Self::Polygon { evenodd, points } => point_in_polygon(points, x, y, *evenodd),
        }
    }

    #[inline]
    pub fn coverage(&self, x: f32, y: f32) -> f32 {
        match self {
            Self::Rounded(rc) => rc.coverage(x, y),
            Self::Circle { cx, cy, r } => {
                if *r <= 0.0 {
                    return 0.0;
                }
                (0.5 - ((x - cx).hypot(y - cy) - r)).clamp(0.0, 1.0)
            }
            Self::Polygon { evenodd, points } => polygon_coverage(points, x, y, *evenodd),
        }
    }

    #[inline]
    pub fn full_row(&self, x0: f32, x1: f32, y: f32) -> bool {
        match self {
            Self::Rounded(_) | Self::Circle { .. } => {
                self.coverage(x0, y) == 1.0 && self.coverage(x1, y) == 1.0
            }
            // Polygons may be concave, so endpoint coverage does not guarantee interior coverage.
            Self::Polygon { .. } => false,
        }
    }

    #[inline]
    fn interior_row_span(&self, py_f: f32, b: i32, e: i32) -> (i32, i32) {
        match self {
            Self::Rounded(clip) => interior_span(
                clip.center.0,
                clip.half.0,
                clip.half.1,
                py_f - clip.center.1,
                clip.max_radius,
                b,
                e,
            ),
            Self::Circle { cx, cy, r } => {
                let r_in = r - 0.5;
                let dy = (py_f - cy).abs();
                if r_in <= 0.0 || dy >= r_in {
                    return (b, b);
                }
                let half_w = (r_in * r_in - dy * dy).sqrt();
                let left = (cx - half_w + 0.5).ceil() as i32;
                let right = (cx + half_w - 0.5).floor() as i32;
                let nb = b.max(left);
                let ne = e.min(right);
                if nb < ne { (nb, ne) } else { (b, b) }
            }
            Self::Polygon { .. } => (b, b),
        }
    }
}

type CustomBandOp = Arc<dyn Fn(&mut Painter, i32, i32) + Send + Sync>;

struct RecordedGlyph {
    gx0: i32,
    gy0: i32,
    gx1: i32,
    gy1: i32,
    glyph: Arc<RasterizedGlyph>,
    /// True when the source glyph bitmap is blitted rotated 90° clockwise
    /// 0 = upright, 1 = 90° clockwise, 2 = 90° counterclockwise (`sideways-lr`).
    rotate: u8,
}

pub(crate) enum PaintOp {
    Clear {
        packed: u32,
    },
    PushClip {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
    PushRoundedClip {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
    },
    PushClipShape {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        shape: ClipShape,
    },
    PushViewportClip {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
    PopClip,
    PunchTransparent {
        y0: i32,
        y1: i32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
    },
    FillRect {
        y0: i32,
        y1: i32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        rgba: [u8; 4],
    },
    FillRoundedRect {
        y0: i32,
        y1: i32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        rgba: [u8; 4],
    },
    ShadedRounded {
        y0: i32,
        y1: i32,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        radii: [f32; 4],
        sample_x0: i32,
        sample_y0: i32,
        varies_x: bool,
        varies_y: bool,
        data_off: usize,
        row_stride_bytes: usize,
    },
    BoxShadow {
        y0: i32,
        y1: i32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        offset_x: f32,
        offset_y: f32,
        blur: f32,
        spread: f32,
        rgba: [u8; 4],
    },
    Border {
        y0: i32,
        y1: i32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        widths: [f32; 4],
        colors: [[u8; 4]; 4],
    },
    Line {
        y0: i32,
        y1: i32,
        lx0: f32,
        ly0: f32,
        lx1: f32,
        ly1: f32,
        thickness: f32,
        rgba: [u8; 4],
    },
    ImageResource {
        y0: i32,
        y1: i32,
        x: f32,
        y: f32,
        dst_w: f32,
        dst_h: f32,
        radii: [f32; 4],
        resource: ImageResource,
        opacity: f32,
    },
    RgbaBuffer {
        y0: i32,
        y1: i32,
        x: f32,
        y: f32,
        dst_w: f32,
        dst_h: f32,
        radii: [f32; 4],
        data: Arc<[u8]>,
        src_w: u32,
        src_h: u32,
        src_opaque: bool,
        opacity: f32,
    },
    MaskedImage {
        y0: i32,
        y1: i32,
        x: f32,
        y: f32,
        dst_w: f32,
        dst_h: f32,
        data: Arc<[u8]>,
        src_w: u32,
        src_h: u32,
        tint_rgba: [u8; 4],
    },
    GlyphRun {
        y0: i32,
        y1: i32,
        start: usize,
        len: usize,
        rgba: [u8; 4],
    },
    Custom {
        y0: i32,
        y1: i32,
        halo: i32,
        op: CustomBandOp,
    },
}

#[derive(Default)]
pub(crate) struct DisplayRecorder {
    pub(crate) ops: Vec<PaintOp>,
    pub(crate) shaded_arena: Vec<u8>,
    glyph_arena: Vec<RecordedGlyph>,
}

/// Thread-safe (`Send + Sync`) recorded 2D display list that can be replayed across
/// disjoint horizontal scanline bands in parallel on `TabPool` with 100% bit-exact output.
pub struct PaintDisplayList {
    ops: Vec<PaintOp>,
    shaded_arena: Vec<u8>,
    glyph_arena: Vec<RecordedGlyph>,
    height: u32,
}

thread_local! {
    static BAND_REPLAY_PAINTER: RefCell<Painter> = RefCell::new(Painter::new(1, 1));
}

impl PaintDisplayList {
    /// Storage owned by the command buffers, excluding shared resources.
    pub fn buffer_bytes(&self) -> usize {
        self.ops.capacity() * std::mem::size_of::<PaintOp>()
            + self.shaded_arena.capacity()
            + self.glyph_arena.capacity() * std::mem::size_of::<RecordedGlyph>()
    }

    #[inline]
    pub fn op_count(&self) -> usize {
        self.ops.len()
    }

    #[inline]
    pub fn starts_with_clear(&self) -> bool {
        matches!(self.ops.first(), Some(PaintOp::Clear { .. }))
    }

    #[inline]
    pub fn has_custom_halo(&self) -> bool {
        self.ops
            .iter()
            .any(|op| matches!(op, PaintOp::Custom { halo, .. } if *halo > 0))
    }

    /// Replays all recorded commands overlapping `[band_y0, band_y0 + band_h)` into `band_pixels`.
    /// When `preserve_backdrop` is true and the display list does not begin with `clear()`,
    /// existing pixels in `band_pixels` are preserved before compositing partial damage rects.
    pub fn replay_band(
        &self,
        band_y0: i32,
        band_pixels: &mut [u32],
        width: u32,
        preserve_backdrop: bool,
    ) {
        let stride = width as usize;
        if stride == 0 || band_pixels.is_empty() {
            return;
        }
        let band_h = (band_pixels.len() / stride) as i32;
        if band_h <= 0 {
            return;
        }
        let band_y1 = band_y0 + band_h;
        let band_len = (band_h as usize) * stride;
        let need_seed = preserve_backdrop && !self.starts_with_clear();
        let max_halo = if need_seed {
            0
        } else {
            self.ops
                .iter()
                .filter_map(|op| match op {
                    PaintOp::Custom { y0, y1, halo, .. }
                        if *halo > 0 && *y1 > band_y0 && *y0 < band_y1 =>
                    {
                        Some(*halo)
                    }
                    _ => None,
                })
                .max()
                .unwrap_or(0)
        };
        let render_y0 = band_y0.saturating_sub(max_halo).max(0);
        let render_y1 = band_y1.saturating_add(max_halo).min(self.height.max(band_y1 as u32) as i32);
        let render_len = (render_y1 - render_y0) as usize * stride;

        BAND_REPLAY_PAINTER.with(|cell| {
            let mut p = cell.borrow_mut();
            p.width = width;
            p.height = render_y1.max(1) as u32;
            p.base_y = render_y0;
            p.recorder = None;
            p.curves.clear();
            p.curve_base = 0;
            p.saved_bases.clear();
            p.clip_stack.clear();
            p.clip_stack.push(ClipRect {
                x0: 0,
                y0: render_y0,
                x1: width as i32,
                y1: render_y1,
            });
            if p.pixels.len() != render_len {
                p.pixels.resize(render_len, 0);
            }
            if need_seed {
                p.pixels.copy_from_slice(&band_pixels[..band_len]);
            }

            for op in &self.ops {
                match op {
                    PaintOp::Clear { packed } => {
                        ferrum_platform::pixels::fill_solid(&mut p.pixels[..render_len], *packed);
                    }
                    PaintOp::PushClip { x, y, w, h } => {
                        p.push_clip(*x, *y, *w, *h);
                    }
                    PaintOp::PushRoundedClip { x, y, w, h, radii } => {
                        p.push_rounded_clip(*x, *y, *w, *h, *radii);
                    }
                    PaintOp::PushClipShape { x, y, w, h, shape } => {
                        p.push_clip_shape(*x, *y, *w, *h, shape.clone());
                    }
                    PaintOp::PushViewportClip { x, y, w, h } => {
                        p.push_viewport_clip(*x, *y, *w, *h);
                    }
                    PaintOp::PopClip => {
                        p.pop_clip();
                    }
                    PaintOp::PunchTransparent {
                        y0,
                        y1,
                        x,
                        y,
                        w,
                        h,
                        radii,
                    } => {
                        if *y1 > render_y0 && *y0 < render_y1 {
                            p.punch_transparent_rounded_rect(*x, *y, *w, *h, *radii);
                        }
                    }
                    PaintOp::FillRect {
                        y0,
                        y1,
                        x,
                        y,
                        w,
                        h,
                        rgba,
                    } => {
                        if *y1 > render_y0 && *y0 < render_y1 {
                            p.fill_rect(*x, *y, *w, *h, *rgba);
                        }
                    }
                    PaintOp::FillRoundedRect {
                        y0,
                        y1,
                        x,
                        y,
                        w,
                        h,
                        radii,
                        rgba,
                    } => {
                        if *y1 > render_y0 && *y0 < render_y1 {
                            p.fill_rounded_rect(*x, *y, *w, *h, *radii, *rgba);
                        }
                    }
                    PaintOp::ShadedRounded {
                        y0,
                        y1,
                        x,
                        y,
                        width,
                        height,
                        radii,
                        sample_x0,
                        sample_y0,
                        varies_x,
                        varies_y,
                        data_off,
                        row_stride_bytes,
                    } => {
                        if *y1 > render_y0 && *y0 < render_y1 {
                            p.replay_shaded_rounded(
                                *x,
                                *y,
                                *width,
                                *height,
                                *radii,
                                *sample_x0,
                                *sample_y0,
                                *varies_x,
                                *varies_y,
                                &self.shaded_arena,
                                *data_off,
                                *row_stride_bytes,
                            );
                        }
                    }
                    PaintOp::BoxShadow {
                        y0,
                        y1,
                        x,
                        y,
                        w,
                        h,
                        radii,
                        offset_x,
                        offset_y,
                        blur,
                        spread,
                        rgba,
                    } => {
                        if *y1 > render_y0 && *y0 < render_y1 {
                            p.draw_box_shadow(
                                *x, *y, *w, *h, *radii, *offset_x, *offset_y, *blur, *spread,
                                *rgba,
                            );
                        }
                    }
                    PaintOp::Border {
                        y0,
                        y1,
                        x,
                        y,
                        w,
                        h,
                        radii,
                        widths,
                        colors,
                    } => {
                        if *y1 > render_y0 && *y0 < render_y1 {
                            p.stroke_rounded_border(*x, *y, *w, *h, *radii, *widths, *colors);
                        }
                    }
                    PaintOp::Line {
                        y0,
                        y1,
                        lx0,
                        ly0,
                        lx1,
                        ly1,
                        thickness,
                        rgba,
                    } => {
                        if *y1 > render_y0 && *y0 < render_y1 {
                            p.draw_line(*lx0, *ly0, *lx1, *ly1, *thickness, *rgba);
                        }
                    }
                    PaintOp::ImageResource {
                        y0,
                        y1,
                        x,
                        y,
                        dst_w,
                        dst_h,
                        radii,
                        resource,
                        opacity,
                    } => {
                        if *y1 > render_y0 && *y0 < render_y1 {
                            p.draw_image_resource(*x, *y, *dst_w, *dst_h, *radii, resource, *opacity);
                        }
                    }
                    PaintOp::RgbaBuffer {
                        y0,
                        y1,
                        x,
                        y,
                        dst_w,
                        dst_h,
                        radii,
                        data,
                        src_w,
                        src_h,
                        src_opaque,
                        opacity,
                    } => {
                        if *y1 > render_y0 && *y0 < render_y1 {
                            p.draw_rgba_buffer_with_opacity(
                                *x,
                                *y,
                                *dst_w,
                                *dst_h,
                                *radii,
                                data,
                                *src_w,
                                *src_h,
                                *src_opaque,
                                *opacity,
                            );
                        }
                    }
                    PaintOp::MaskedImage {
                        y0,
                        y1,
                        x,
                        y,
                        dst_w,
                        dst_h,
                        data,
                        src_w,
                        src_h,
                        tint_rgba,
                    } => {
                        if *y1 > render_y0 && *y0 < render_y1 {
                            p.draw_masked_rgba_slice(
                                *x, *y, *dst_w, *dst_h, data, *src_w, *src_h, *tint_rgba,
                            );
                        }
                    }
                    PaintOp::GlyphRun {
                        y0,
                        y1,
                        start,
                        len,
                        rgba,
                    } => {
                        if *y1 > render_y0 && *y0 < render_y1 {
                            p.replay_glyph_run(
                                &self.glyph_arena[*start..*start + *len],
                                *rgba,
                            );
                        }
                    }
                    PaintOp::Custom { y0, y1, op, .. } => {
                        if *y1 > render_y0 && *y0 < render_y1 {
                            op(&mut p, render_y0, render_y1);
                        }
                    }
                }
            }

            let copy_off = (band_y0 - render_y0) as usize * stride;
            band_pixels[..band_len].copy_from_slice(&p.pixels[copy_off..copy_off + band_len]);
        });
    }
}

pub struct Painter {
    pub width: u32,
    pub height: u32,
    /// Top-down premultiplied 32-bit `0xAARRGGBB` (Win32 BGRA in little-endian memory).
    pub pixels: Vec<u32>,
    base_y: i32,
    clip_stack: Vec<ClipRect>,
    curves: Vec<(usize, ClipShape)>,
    curve_base: usize,
    saved_bases: Vec<(usize, usize)>,
    sample_buf: Vec<ferrum_platform::pixels::Sample>,
    row_buf: Vec<u8>,
    pub(crate) recorder: Option<DisplayRecorder>,
}

impl Painter {
    pub fn new(width: u32, height: u32) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        Self {
            width: w,
            height: h,
            pixels: vec![0xFF_FF_FF_FF; (w as usize) * (h as usize)],
            base_y: 0,
            curves: Vec::new(),
            curve_base: 0,
            saved_bases: Vec::new(),
            sample_buf: Vec::new(),
            row_buf: Vec::new(),
            recorder: None,
            clip_stack: vec![ClipRect {
                x0: 0,
                y0: 0,
                x1: w as i32,
                y1: h as i32,
            }],
        }
    }

    /// Temporary premultiplied surface. Its caller enforces a per-frame
    /// pixel budget and may discard the layer if allocation fails.
    pub fn transparent(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
            return None;
        }
        let len=(width as usize).checked_mul(height as usize)?;
        let mut pixels=Vec::new();
        pixels.try_reserve_exact(len).ok()?;
        pixels.resize(len,0);
        Some(Self {
            width, height, pixels, base_y: 0, curves: Vec::new(), curve_base: 0, saved_bases: Vec::new(),
            sample_buf: Vec::new(), row_buf: Vec::new(), recorder: None,
            clip_stack: vec![ClipRect {x0:0,y0:0,x1:width as i32,y1:height as i32}],
        })
    }

    #[inline(always)]
    pub fn row_offset(&self, py: i32) -> usize {
        debug_assert!(py >= self.base_y, "py={} < base_y={}", py, self.base_y);
        (py - self.base_y) as usize * (self.width as usize)
    }

    #[inline]
    pub fn is_recording(&self) -> bool {
        self.recorder.is_some()
    }

    pub fn begin_recording(&mut self) {
        self.recorder = Some(DisplayRecorder::default());
    }

    /// A recording surface has a logical clip but no full-size pixel
    /// backing. Its commands are rasterized later into bounded bands.
    pub fn record_display_list(
        width: u32,
        height: u32,
        draw: impl FnOnce(&mut Self),
    ) -> Option<PaintDisplayList> {
        if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
            return None;
        }
        let mut recorder = Self::new(1, 1);
        recorder.width = width;
        recorder.height = height;
        recorder.clip_stack[0].x1 = width as i32;
        recorder.clip_stack[0].y1 = height as i32;
        recorder.begin_recording();
        draw(&mut recorder);
        recorder.finish_recording()
    }

    pub fn finish_recording(&mut self) -> Option<PaintDisplayList> {
        let height = self.height;
        self.recorder.take().map(|rec| PaintDisplayList {
            ops: rec.ops,
            shaded_arena: rec.shaded_arena,
            glyph_arena: rec.glyph_arena,
            height,
        })
    }

    pub fn record_custom(
        &mut self,
        y0: i32,
        y1: i32,
        op: impl Fn(&mut Painter, i32, i32) + Send + Sync + 'static,
    ) {
        self.record_custom_with_halo(y0, y1, 0, op);
    }

    pub fn record_custom_with_halo(
        &mut self,
        y0: i32,
        y1: i32,
        halo: i32,
        op: impl Fn(&mut Painter, i32, i32) + Send + Sync + 'static,
    ) {
        if y0 < y1
            && let Some(rec) = &mut self.recorder
        {
            rec.ops.push(PaintOp::Custom {
                y0,
                y1,
                halo: halo.max(0),
                op: Arc::new(op),
            });
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        let w = width.max(1);
        let h = height.max(1);
        if self.width != w || self.height != h {
            self.width = w;
            self.height = h;
            self.pixels.resize((w as usize) * (h as usize), 0xFF_FF_FF_FF);
        }
        self.base_y = 0;
        self.recorder = None;
        self.curves.clear();
        self.curve_base = 0;
        self.saved_bases.clear();
        self.clip_stack.clear();
        self.clip_stack.push(ClipRect {
            x0: 0,
            y0: 0,
            x1: w as i32,
            y1: h as i32,
        });
    }

    #[inline]
    pub fn current_clip(&self) -> ClipRect {
        *self.clip_stack.last().unwrap()
    }

    /// Anti-aliased coverage of the active clip stack (rectangular clips plus
    /// rounded/shape curves) at a device-space pixel centre.
    pub fn clip_coverage(&self, x: f32, y: f32) -> f32 {
        let clip = self.current_clip();
        if x < clip.x0 as f32 || x >= clip.x1 as f32 || y < clip.y0 as f32 || y >= clip.y1 as f32 {
            return 0.;
        }
        let mut cov = 1.0f32;
        for (_, shape) in &self.curves[self.curve_base..] {
            cov = cov.min(shape.coverage(x, y));
            if cov <= 0. {
                return 0.;
            }
        }
        cov
    }

    #[inline]
    fn push_clip_inner(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let next = ClipRect {
            x0: x.floor() as i32,
            y0: y.floor() as i32,
            x1: (x + w).ceil() as i32,
            y1: (y + h).ceil() as i32,
        };
        let merged = self.current_clip().intersect(next);
        self.clip_stack.push(merged);
    }

    pub fn push_clip(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.push_clip_inner(x, y, w, h);
        if let Some(rec) = &mut self.recorder {
            rec.ops.push(PaintOp::PushClip { x, y, w, h });
        }
    }

    pub fn push_rounded_clip(&mut self, x: f32, y: f32, w: f32, h: f32, radii: [f32; 4]) {
        self.push_clip_inner(x, y, w, h);
        if radii.iter().any(|&r| r > 0.25) && !self.current_clip().is_empty() {
            self.curves.push((
                self.clip_stack.len(),
                ClipShape::Rounded(RoundedClip::new(x, y, w, h, radii)),
            ));
        }
        if let Some(rec) = &mut self.recorder {
            rec.ops.push(PaintOp::PushRoundedClip { x, y, w, h, radii });
        }
    }

    pub fn push_clip_shape(&mut self, x: f32, y: f32, w: f32, h: f32, shape: ClipShape) {
        self.push_clip_inner(x, y, w, h);
        if let Some(rec) = &mut self.recorder {
            rec.ops.push(PaintOp::PushClipShape {
                x,
                y,
                w,
                h,
                shape: shape.clone(),
            });
        }
        let needs_curve = match &shape {
            ClipShape::Rounded(rc) => rc.max_radius > 0.25,
            ClipShape::Circle { .. } | ClipShape::Polygon { .. } => true,
        };
        if needs_curve && !self.current_clip().is_empty() {
            self.curves.push((self.clip_stack.len(), shape));
        }
    }

    /// Pushes a viewport-level clip intersected only with the root canvas clip,
    /// allowing `position: fixed` subtrees to escape ancestor `overflow: hidden` clips
    /// per CSS Positioned Layout §3.
    pub fn push_viewport_clip(&mut self, x: f32, y: f32, w: f32, h: f32) {
        let next = ClipRect {
            x0: x.floor() as i32,
            y0: y.floor() as i32,
            x1: (x + w).ceil() as i32,
            y1: (y + h).ceil() as i32,
        };
        let root_clip = self.clip_stack[0];
        self.clip_stack.push(root_clip.intersect(next));
        self.saved_bases.push((self.clip_stack.len(), self.curve_base));
        self.curve_base = self.curves.len();
        if let Some(rec) = &mut self.recorder {
            rec.ops.push(PaintOp::PushViewportClip { x, y, w, h });
        }
    }

    pub fn pop_clip(&mut self) {
        let depth = self.clip_stack.len();
        if self.curves.last().is_some_and(|&(d, _)| d == depth) {
            self.curves.pop();
        }
        if self.saved_bases.last().is_some_and(|&(d, _)| d == depth) {
            self.curve_base = self.saved_bases.pop().unwrap().1;
        }
        if depth > 1 {
            self.clip_stack.pop();
        }
        if let Some(rec) = &mut self.recorder {
            rec.ops.push(PaintOp::PopClip);
        }
    }

    pub fn clear(&mut self, rgba: [u8; 4]) {
        let lane = |v: u8| ((v as u32 * rgba[3] as u32 + 127) / 255) as u8;
        let packed = pack_bgra(lane(rgba[0]), lane(rgba[1]), lane(rgba[2]), rgba[3]);
        if let Some(rec) = &mut self.recorder {
            rec.ops.push(PaintOp::Clear { packed });
            return;
        }
        ferrum_platform::pixels::fill_solid(&mut self.pixels, packed);
    }

    /// Shifts pixels inside `[x .. x + w) x [y .. y + h)` vertically in-place by
    /// `delta_y` rows (`delta_y > 0` moves content UP; `delta_y < 0` moves content DOWN).
    pub fn scroll_rect_y(&mut self, x: usize, y: usize, w: usize, h: usize, delta_y: isize) {
        let pw = self.width as usize;
        let ph = self.height as usize;
        let x0 = x.min(pw);
        let y0 = y.min(ph);
        let rw = w.min(pw - x0);
        let rh = h.min(ph - y0);
        ferrum_platform::pixels::shift_rect_rows(&mut self.pixels, pw, x0, y0, rw, rh, delta_y);
    }

    /// Punches a transparent `0x0000_0000` hole inside `(x, y, w, h)` while honoring
    /// active `self.curves` rounded clips (scaling existing premultiplied BGRA by
    /// `(1 - cov)` along rounded corner arcs for fringe-free D3D11 video compositing).
    pub fn clear_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.punch_transparent_rounded_rect(x, y, w, h, [0.0; 4]);
    }

    /// Alias for [`Self::clear_rect`]: punches a transparent hole honoring active rounded clips.
    pub fn punch_transparent_rect(&mut self, x: f32, y: f32, w: f32, h: f32) {
        self.punch_transparent_rounded_rect(x, y, w, h, [0.0; 4]);
    }

    /// Punches a transparent `0x0000_0000` hole shaped by `radii` and intersected with
    /// active `self.curves` rounded clips. Fully covered interior spans use AVX2
    /// `fill_solid(0)`; anti-aliased corner pixels scale existing premultiplied BGRA
    /// by `(1 - cov)` so hardware Pass 2 (`ONE, INV_SRC_ALPHA`) blends without fringes.
    pub fn punch_transparent_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
    ) {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let clip = self.current_clip();
        let has_radius = radii.iter().any(|&r| r > 0.25);
        let x0 = if has_radius {
            x.floor() as i32
        } else {
            x.round() as i32
        }
        .max(clip.x0);
        let y0 = if has_radius {
            y.floor() as i32
        } else {
            y.round() as i32
        }
        .max(clip.y0);
        let x1 = if has_radius {
            (x + w).ceil() as i32
        } else {
            (x + w).round() as i32
        }
        .min(clip.x1);
        let y1 = if has_radius {
            (y + h).ceil() as i32
        } else {
            (y + h).round() as i32
        }
        .min(clip.y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        if let Some(rec) = &mut self.recorder {
            rec.ops.push(PaintOp::PunchTransparent {
                y0,
                y1,
                x,
                y,
                w,
                h,
                radii,
            });
            return;
        }
        if !has_radius && self.curve_base == self.curves.len() {
            if x0 == 0 && x1 == self.width as i32 {
                let start = self.row_offset(y0);
                let end = self.row_offset(y1);
                ferrum_platform::pixels::fill_solid(&mut self.pixels[start..end], 0);
            } else {
                for py in y0..y1 {
                    let row = self.row_offset(py);
                    ferrum_platform::pixels::fill_solid(
                        &mut self.pixels[row + x0 as usize..row + x1 as usize],
                        0,
                    );
                }
            }
            return;
        }
        let r = clamp_radii(radii, w, h);
        let max_r = r.into_iter().fold(0.0f32, f32::max);
        let (hw, hh) = (w * 0.5, h * 0.5);
        let (cx, cy) = (x + hw, y + hh);
        for py in y0..y1 {
            let py_f = py as f32 + 0.5;
            let (rb, re) = if has_radius {
                interior_span(cx, hw, hh, py_f - cy, max_r, x0, x1)
            } else {
                (x0, x1)
            };
            let (ib, ie) = self.inner_clip_span(rb, re, py);
            let row = self.row_offset(py);
            if ib < ie {
                ferrum_platform::pixels::fill_solid(
                    &mut self.pixels[row + ib as usize..row + ie as usize],
                    0,
                );
            }
            for px in (x0..ib).chain(ie..x1) {
                let px_f = px as f32 + 0.5;
                let mut cov = if has_radius {
                    (0.5 - sdf_rounded_box(px_f - cx, py_f - cy, hw, hh, r)).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                for (_, curve) in &self.curves[self.curve_base..] {
                    cov = cov.min(curve.coverage(px_f, py_f));
                    if cov <= 0.0 {
                        break;
                    }
                }
                if cov <= 0.0 {
                    continue;
                }
                let idx = row + px as usize;
                if cov >= 1.0 {
                    self.pixels[idx] = 0;
                } else {
                    let keep = ((1.0 - cov) * 255.0).round() as u32;
                    let dst = self.pixels[idx];
                    let pair = |v: u32| {
                        let prod = (v & 0x00FF_00FF) * keep + 0x0080_0080;
                        ((prod + ((prod >> 8) & 0x00FF_00FF)) >> 8) & 0x00FF_00FF
                    };
                    self.pixels[idx] = pair(dst) | (pair(dst >> 8) << 8);
                }
            }
        }
    }

    #[inline]
    pub fn blend_px(&mut self, x: i32, y: i32, r: u8, g: u8, b: u8, a: u8) {
        if a == 0 {
            return;
        }
        let a = if self.curve_base < self.curves.len() {
            let mut mask: f32 = 1.;
            for (_, clip) in &self.curves[self.curve_base..] {
                mask = mask.min(clip.coverage(x as f32 + 0.5, y as f32 + 0.5));
                if mask <= 0. { return; }
            }
            (a as f32 * mask + 0.5) as u8
        } else { a };
        let idx = self.row_offset(y) + (x as usize);
        if a == 255 {
            self.pixels[idx] = pack_bgra(r, g, b, 255);
            return;
        }
        let dst = self.pixels[idx];
        let inv_a = 255 - (a as u32);
        let a32 = a as u32;
        let dr = (dst >> 16) & 0xFF;
        let dg = (dst >> 8) & 0xFF;
        let db = dst & 0xFF;
        let out_r = ((r as u32 * a32 + dr * inv_a + 127) / 255) as u8;
        let out_g = ((g as u32 * a32 + dg * inv_a + 127) / 255) as u8;
        let out_b = ((b as u32 * a32 + db * inv_a + 127) / 255) as u8;
        let out_a = (a32 + ((dst >> 24) * inv_a + 127) / 255) as u8;
        self.pixels[idx] = pack_bgra(out_r, out_g, out_b, out_a);
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, rgba: [u8; 4]) {
        if w <= 0.0 || h <= 0.0 || rgba[3] == 0 {
            return;
        }
        let clip = self.current_clip();
        let x0 = (x.round() as i32).max(clip.x0);
        let y0 = (y.round() as i32).max(clip.y0);
        let x1 = ((x + w).round() as i32).min(clip.x1);
        let y1 = ((y + h).round() as i32).min(clip.y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        if let Some(rec) = &mut self.recorder {
            rec.ops.push(PaintOp::FillRect {
                y0,
                y1,
                x,
                y,
                w,
                h,
                rgba,
            });
            return;
        }

        if rgba[3] == 255 && self.curve_base == self.curves.len() {
            let packed = pack_bgra(rgba[0], rgba[1], rgba[2], 255);
            if x0 == 0 && x1 == self.width as i32 {
                let start = self.row_offset(y0);
                let end = self.row_offset(y1);
                ferrum_platform::pixels::fill_solid(&mut self.pixels[start..end], packed);
            } else {
                for py in y0..y1 {
                    let row = self.row_offset(py);
                    ferrum_platform::pixels::fill_solid(
                        &mut self.pixels[row + x0 as usize..row + x1 as usize],
                        packed,
                    );
                }
            }
        } else {
            for py in y0..y1 {
                self.fill_span(x0, x1, py, rgba);
            }
        }
    }

    #[inline]
    fn full_span(&self, x0: i32, x1: i32, y: i32) -> bool {
        self.curves[self.curve_base..]
            .iter()
            .all(|(_, clip)| clip.full_row(x0 as f32 + 0.5, x1 as f32 - 0.5, y as f32 + 0.5))
    }

    /// Narrows `[x0, x1)` on row `y` to the largest sub-interval guaranteed to
    /// have full `1.0` coverage across all active clip shapes so interior pixels
    /// still hit AVX2 bulk kernels even on rounded-corner or circular rows.
    #[inline]
    fn inner_clip_span(&self, x0: i32, x1: i32, y: i32) -> (i32, i32) {
        if self.curve_base == self.curves.len() || x0 >= x1 {
            return (x0, x1);
        }
        if self.full_span(x0, x1, y) {
            return (x0, x1);
        }
        let py_f = y as f32 + 0.5;
        let (mut b, mut e) = (x0, x1);
        for (_, clip) in &self.curves[self.curve_base..] {
            (b, e) = clip.interior_row_span(py_f, b, e);
            if b >= e {
                return (x0, x0);
            }
        }
        (b, e)
    }

    fn fill_span(&mut self, x0: i32, x1: i32, y: i32, rgba: [u8; 4]) {
        if x0 >= x1 {
            return;
        }
        let (ib, ie) = self.inner_clip_span(x0, x1, y);
        if ib < ie {
            let start = self.row_offset(y);
            let dest = &mut self.pixels[start + ib as usize..start + ie as usize];
            if rgba[3] == 255 {
                ferrum_platform::pixels::fill_solid(dest, pack_bgra(rgba[0], rgba[1], rgba[2], 255));
            } else {
                ferrum_platform::pixels::overlay(dest, rgba);
            }
        }
        for x in (x0..ib).chain(ie..x1) {
            self.blend_px(x, y, rgba[0], rgba[1], rgba[2], rgba[3]);
        }
    }

    pub fn fill_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        rgba: [u8; 4],
    ) {
        if w <= 0.0 || h <= 0.0 || rgba[3] == 0 {
            return;
        }
        if radii.iter().all(|&r| r <= 0.25) {
            self.fill_rect(x, y, w, h, rgba);
            return;
        }

        let r = clamp_radii(radii, w, h);
        let clip = self.current_clip();
        let x0 = (x.floor() as i32).max(clip.x0);
        let y0 = (y.floor() as i32).max(clip.y0);
        let x1 = ((x + w).ceil() as i32).min(clip.x1);
        let y1 = ((y + h).ceil() as i32).min(clip.y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        if let Some(rec) = &mut self.recorder {
            rec.ops.push(PaintOp::FillRoundedRect {
                y0,
                y1,
                x,
                y,
                w,
                h,
                radii,
                rgba,
            });
            return;
        }

        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let hw = w * 0.5;
        let hh = h * 0.5;

        let radius=r.into_iter().fold(0., f32::max);
        for py in y0..y1 {
            let fy = py as f32 + 0.5 - cy;
            let (begin,end)=interior_span(cx,hw,hh,fy,radius,x0,x1);
            self.fill_span(begin,end,py,rgba);
            for px in (x0..begin).chain(end..x1) {
                let fx = px as f32 + 0.5 - cx;
                let dist = sdf_rounded_box(fx, fy, hw, hh, r);
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.002 {
                    let a = ((rgba[3] as f32) * cov).round() as u8;
                    self.blend_px(px, py, rgba[0], rgba[1], rgba[2], a);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn fill_linear_gradient_rounded(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        angle_deg: f32,
        stops: &[(f32, [u8; 4])],
    ) {
        if w <= 0.0 || h <= 0.0 || stops.is_empty() {
            return;
        }
        let rad=angle_deg*PI/180.0;
        let dx=rad.sin();
        let dy=-rad.cos();
        let len=(dx.abs()*w+dy.abs()*h).max(1.);
        self.fill_shaded_rounded(x,y,w,h,radii,dx.abs()>1e-6,dy.abs()>1e-6,|px,py| {
            let t = ((px-w*0.5)*dx+(py-h*0.5)*dy)/len+0.5;
            sample_gradient_stops(stops,t.clamp(0.,1.))
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_box_shadow(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        offset_x: f32,
        offset_y: f32,
        blur: f32,
        spread: f32,
        rgba: [u8; 4],
    ) {
        if w <= 0.0 || h <= 0.0 || rgba[3] == 0 {
            return;
        }
        let sx = x + offset_x - spread;
        let sy = y + offset_y - spread;
        let sw = (w + spread * 2.0).max(1.0);
        let sh = (h + spread * 2.0).max(1.0);
        let sr = clamp_radii(
            [
                (radii[0] + spread).max(0.0),
                (radii[1] + spread).max(0.0),
                (radii[2] + spread).max(0.0),
                (radii[3] + spread).max(0.0),
            ],
            sw,
            sh,
        );

        let blur_eff = blur.max(0.5);
        let pad = blur_eff * 1.6;
        let clip = self.current_clip();
        let x0 = ((sx - pad).floor() as i32).max(clip.x0);
        let y0 = ((sy - pad).floor() as i32).max(clip.y0);
        let x1 = ((sx + sw + pad).ceil() as i32).min(clip.x1);
        let y1 = ((sy + sh + pad).ceil() as i32).min(clip.y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        if let Some(rec) = &mut self.recorder {
            rec.ops.push(PaintOp::BoxShadow {
                y0,
                y1,
                x,
                y,
                w,
                h,
                radii,
                offset_x,
                offset_y,
                blur,
                spread,
                rgba,
            });
            return;
        }

        let scx = sx + sw * 0.5;
        let scy = sy + sh * 0.5;
        let shw = sw * 0.5;
        let shh = sh * 0.5;

        let ocx = x + w * 0.5;
        let ocy = y + h * 0.5;
        let ohw = w * 0.5;
        let ohh = h * 0.5;
        let orig_r = clamp_radii(radii, w, h);
        let orig_r_max = orig_r.into_iter().fold(0.0f32, f32::max);
        let sr_max = sr.into_iter().fold(0.0f32, f32::max);
        let blur_top = blur_eff * 1.2;
        let inv_blur = 1.0 / (blur_eff * 1.7);

        // Fast 1D vertical side-strip path: on middle rows strictly along the straight
        // vertical edges of both the original and shadow boxes, both `inner_d` and `sd`
        // depend ONLY on `px`. Precompute the 1D horizontal alpha profile once and blit
        // the entire left/right bands with AVX2 `glyph_repeat_row` (`glyph_blend_avx2_asm`).
        let (mid_y0, mid_y1) = if self.curve_base == self.curves.len() {
            let lim_o = ohh - orig_r_max - 2.0;
            let mid_skip_b = ((ocx - ohw + 1.0).ceil() as i32).clamp(x0, x1);
            let mid_skip_e = ((ocx + ohw - 1.0).floor() as i32).clamp(mid_skip_b, x1);
            let max_depth = |a: i32, b: i32| -> f32 {
                if a >= b {
                    return 0.0;
                }
                let af = a as f32 + 0.5;
                let bf = (b - 1) as f32 + 0.5;
                if scx >= af && scx <= bf {
                    shw
                } else {
                    (shw - (af - scx).abs())
                        .max(shw - (bf - scx).abs())
                        .max(0.0)
                }
            };
            let lim_s = shh
                - sr_max
                    .max(max_depth(x0, mid_skip_b))
                    .max(max_depth(mid_skip_e, x1))
                - 1.0;
            if lim_o > 0.5 && lim_s > 0.5 {
                let oy0 = (ocy - lim_o - 0.5).ceil() as i32;
                let oy1 = (ocy + lim_o - 0.5).floor() as i32 + 1;
                let sy0 = (scy - lim_s - 0.5).ceil() as i32;
                let sy1 = (scy + lim_s - 0.5).floor() as i32 + 1;
                let my0 = oy0.max(sy0).max(y0);
                let my1 = oy1.min(sy1).min(y1);
                if my1 - my0 >= 4 {
                    let left_w = (mid_skip_b - x0) as usize;
                    let right_w = (x1 - mid_skip_e) as usize;
                    let mid_h = (my1 - my0) as usize;
                    let mut mask_buf = std::mem::take(&mut self.row_buf);
                    mask_buf.resize(left_w + right_w, 0);
                    let mut left_any = false;
                    for (i, slot) in mask_buf[..left_w].iter_mut().enumerate() {
                        let px_f = (x0 + i as i32) as f32 + 0.5;
                        let inner_d = (px_f - ocx).abs() - ohw;
                        if inner_d < -0.5 {
                            *slot = 0;
                            continue;
                        }
                        let sd = (px_f - scx).abs() - shw;
                        let u = ((blur_top - sd) * inv_blur).clamp(0.0, 1.0);
                        let falloff = u * u * (3.0 - 2.0 * u);
                        let a = if falloff > 0.004 {
                            ((rgba[3] as f32) * falloff).round() as u8
                        } else {
                            0
                        };
                        *slot = a;
                        left_any |= a != 0;
                    }
                    let mut right_any = false;
                    for (i, slot) in mask_buf[left_w..left_w + right_w].iter_mut().enumerate() {
                        let px_f = (mid_skip_e + i as i32) as f32 + 0.5;
                        let inner_d = (px_f - ocx).abs() - ohw;
                        if inner_d < -0.5 {
                            *slot = 0;
                            continue;
                        }
                        let sd = (px_f - scx).abs() - shw;
                        let u = ((blur_top - sd) * inv_blur).clamp(0.0, 1.0);
                        let falloff = u * u * (3.0 - 2.0 * u);
                        let a = if falloff > 0.004 {
                            ((rgba[3] as f32) * falloff).round() as u8
                        } else {
                            0
                        };
                        *slot = a;
                        right_any |= a != 0;
                    }
                    let stride = self.width as usize;
                    let ink = [rgba[0], rgba[1], rgba[2], 255];
                    if left_any {
                        let base = self.row_offset(my0) + x0 as usize;
                        ferrum_platform::pixels::glyph_repeat_row(
                            &mut self.pixels[base..],
                            stride,
                            &mask_buf[..left_w],
                            left_w,
                            mid_h,
                            ink,
                        );
                    }
                    if right_any {
                        let base = self.row_offset(my0) + mid_skip_e as usize;
                        ferrum_platform::pixels::glyph_repeat_row(
                            &mut self.pixels[base..],
                            stride,
                            &mask_buf[left_w..left_w + right_w],
                            right_w,
                            mid_h,
                            ink,
                        );
                    }
                    self.row_buf = mask_buf;
                    (my0, my1)
                } else {
                    (y0, y0)
                }
            } else {
                (y0, y0)
            }
        } else {
            (y0, y0)
        };

        for py in (y0..mid_y0).chain(mid_y1..y1) {
            let py_f = py as f32 + 0.5;
            // Skip pixels strictly inside the original box (`inner_d < -0.5` guaranteed).
            let (skip_b, skip_e) = interior_span(ocx, ohw, ohh, py_f - ocy, orig_r_max, x0, x1);

            // On rows strictly above/below the original box, the horizontal core between
            // shadow corners has constant SDF and alpha -> batch with AVX2 `fill_span`.
            if skip_b == skip_e && (py_f <= y - 0.5 || py_f >= y + h + 0.5) {
                let vert_dist = (shh - (py_f - scy).abs()).max(0.0);
                let flat_inset = sr_max.max(vert_dist) + 1.0;
                let flat_b = ((scx - shw + flat_inset).ceil() as i32).clamp(x0, x1);
                let flat_e = ((scx + shw - flat_inset).floor() as i32).clamp(flat_b, x1);
                if flat_b < flat_e {
                    let sd = (py_f - scy).abs() - shh;
                    let u = ((blur_top - sd) * inv_blur).clamp(0.0, 1.0);
                    let falloff = u * u * (3.0 - 2.0 * u);
                    if falloff > 0.004 {
                        let a = ((rgba[3] as f32) * falloff).round() as u8;
                        self.fill_span(flat_b, flat_e, py, [rgba[0], rgba[1], rgba[2], a]);
                    }
                    for px in (x0..flat_b).chain(flat_e..x1) {
                        let px_f = px as f32 + 0.5;
                        let sd = sdf_rounded_box(px_f - scx, py_f - scy, shw, shh, sr);
                        let u = ((blur_top - sd) * inv_blur).clamp(0.0, 1.0);
                        let falloff = u * u * (3.0 - 2.0 * u);
                        if falloff > 0.004 {
                            let a = ((rgba[3] as f32) * falloff).round() as u8;
                            self.blend_px(px, py, rgba[0], rgba[1], rgba[2], a);
                        }
                    }
                    continue;
                }
            }

            for px in (x0..skip_b).chain(skip_e..x1) {
                let px_f = px as f32 + 0.5;
                // Mask out interior of original box so translucent boxes don't darken themselves
                let inner_d = sdf_rounded_box(px_f - ocx, py_f - ocy, ohw, ohh, orig_r);
                if inner_d < -0.5 {
                    continue;
                }
                let sd = sdf_rounded_box(px_f - scx, py_f - scy, shw, shh, sr);
                // Smooth Gaussian-like falloff over `[-blur_eff * 0.5 .. blur_eff * 1.4]`
                let u = ((blur_top - sd) * inv_blur).clamp(0.0, 1.0);
                let falloff = u * u * (3.0 - 2.0 * u);
                if falloff > 0.004 {
                    let a = ((rgba[3] as f32) * falloff).round() as u8;
                    self.blend_px(px, py, rgba[0], rgba[1], rgba[2], a);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded_border(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        widths: [f32; 4], // [top, right, bottom, left]
        colors: [[u8; 4]; 4],
    ) {
        if w <= 0.0
            || h <= 0.0
            || widths.iter().all(|&bw| bw <= 0.05)
            || widths
                .iter()
                .zip(colors.iter())
                .all(|(&bw, c)| bw <= 0.05 || c[3] == 0)
        {
            return;
        }
        if self.recorder.is_some() {
            let clip = self.current_clip();
            let x0 = (x.floor() as i32).max(clip.x0);
            let y0 = (y.floor() as i32).max(clip.y0);
            let x1 = ((x + w).ceil() as i32).min(clip.x1);
            let y1 = ((y + h).ceil() as i32).min(clip.y1);
            if x0 < x1 && y0 < y1 {
                self.recorder.as_mut().unwrap().ops.push(PaintOp::Border {
                    y0,
                    y1,
                    x,
                    y,
                    w,
                    h,
                    radii,
                    widths,
                    colors,
                });
            }
            return;
        }

        let widths = widths.map(|bw| if bw > 0.05 { bw } else { 0.0 });
        let uniform_c = colors[0] == colors[1] && colors[0] == colors[2] && colors[0] == colors[3];

        if radii.iter().all(|&r| r <= 0.25) {
            let [bt, br, bb, bl] = widths;
            // Fast 4-rect path when no mitered corner joins two different colors and active widths >= 1px.
            let bt_e = if bt > 0.05 && colors[0][3] > 0 { bt.min(h) } else { 0.0 };
            let bb_e = if bb > 0.05 && colors[2][3] > 0 { bb.min((h - bt_e).max(0.0)) } else { 0.0 };
            let bl_e = if bl > 0.05 && colors[3][3] > 0 { bl.min(w) } else { 0.0 };
            let br_e = if br > 0.05 && colors[1][3] > 0 { br.min((w - bl_e).max(0.0)) } else { 0.0 };
            let active_ge_one = (bt_e == 0.0 || bt >= 0.99)
                && (br_e == 0.0 || br >= 0.99)
                && (bb_e == 0.0 || bb >= 0.99)
                && (bl_e == 0.0 || bl >= 0.99);
            let no_color_miter = uniform_c
                || ((bt <= 0.05 || (bl <= 0.05 && br <= 0.05))
                    && (bb <= 0.05 || (bl <= 0.05 && br <= 0.05)));
            let is_int = |v: f32| (v - v.round()).abs() <= 1e-3;
            let pixel_aligned = is_int(x)
                && is_int(y)
                && is_int(x + w)
                && is_int(y + h)
                && is_int(bt_e)
                && is_int(br_e)
                && is_int(bb_e)
                && is_int(bl_e);
            // Closed 4-sided square borders snap to the exact same `.round()` outer box as
            // `fill_rect` backgrounds (preventing background bleed under fractional inline-block
            // borders), while open-sided segments (`!all_four_sides`, e.g. notched input outlines
            // adjoining rounded neighbors) use subpixel SDF unless already pixel-aligned.
            let all_four_sides = bt_e > 0.0 && br_e > 0.0 && bb_e > 0.0 && bl_e > 0.0;
            if active_ge_one && no_color_miter && (pixel_aligned || all_four_sides) {
                let x0 = x.round();
                let y0 = y.round();
                let x1 = (x + w).round();
                let y1 = (y + h).round();
                let ty1 = (y + bt_e).round().clamp(y0, y1);
                let by0 = (y + h - bb_e).round().clamp(ty1, y1);
                let lx1 = (x + bl_e).round().clamp(x0, x1);
                let rx0 = (x + w - br_e).round().clamp(lx1, x1);
                if bt_e > 0.0 && ty1 > y0 {
                    self.fill_rect(x0, y0, x1 - x0, ty1 - y0, colors[0]);
                }
                if bb_e > 0.0 && y1 > by0 {
                    self.fill_rect(x0, by0, x1 - x0, y1 - by0, colors[2]);
                }
                if by0 > ty1 {
                    if bl_e > 0.0 && lx1 > x0 {
                        self.fill_rect(x0, ty1, lx1 - x0, by0 - ty1, colors[3]);
                    }
                    if br_e > 0.0 && x1 > rx0 {
                        self.fill_rect(rx0, ty1, x1 - rx0, by0 - ty1, colors[1]);
                    }
                }
                return;
            }

            if !no_color_miter {
                // Sharp CSS2.1 mitered borders (supports CSS triangles/diamonds & multi-color borders),
                // skipping the hollow interior and using `fill_span` on straight runs.
                let clip = self.current_clip();
                let x0 = (x.floor() as i32).max(clip.x0);
                let y0 = (y.floor() as i32).max(clip.y0);
                let x1 = ((x + w).ceil() as i32).min(clip.x1);
                let y1 = ((y + h).ceil() as i32).min(clip.y1);
                if x1 <= x0 || y1 <= y0 {
                    return;
                }
                let bx0 = ((x - 0.5).ceil() as i32).clamp(x0, x1);
                let bx1 = ((x + w - 0.5).ceil() as i32).clamp(bx0, x1);
                if bx1 <= bx0 {
                    return;
                }
                let left_end = if bl > 0.05 {
                    ((x + bl - 0.5).ceil() as i32).clamp(bx0, bx1)
                } else {
                    bx0
                };
                let right_start = if br > 0.05 {
                    ((x + w - br - 0.5).floor() as i32 + 1).clamp(left_end, bx1)
                } else {
                    bx1
                };
                for py in y0..y1 {
                    let ty = py as f32 + 0.5 - y;
                    let by = (y + h) - (py as f32 + 0.5);
                    if ty < 0.0 || by <= 0.0 {
                        continue;
                    }
                    let in_top = bt > 0.05 && ty < bt;
                    let in_bot = bb > 0.05 && by < bb;
                    if !in_top && !in_bot {
                        if left_end > bx0 && colors[3][3] > 0 {
                            self.fill_span(bx0, left_end, py, colors[3]);
                        }
                        if bx1 > right_start && colors[1][3] > 0 {
                            self.fill_span(right_start, bx1, py, colors[1]);
                        }
                        continue;
                    }
                    if left_end < right_start && in_top != in_bot {
                        let mid_col = if in_top { colors[0] } else { colors[2] };
                        if mid_col[3] > 0 {
                            self.fill_span(left_end, right_start, py, mid_col);
                        }
                        for px in (bx0..left_end).chain(right_start..bx1) {
                            let lx = px as f32 + 0.5 - x;
                            let rx = (x + w) - (px as f32 + 0.5);
                            let in_left = bl > 0.05 && lx < bl;
                            let in_right = br > 0.05 && rx < br;
                            let col = if in_top
                                && (!in_left || ty * bl <= lx * bt)
                                && (!in_right || ty * br <= rx * bt)
                            {
                                colors[0]
                            } else if in_bot
                                && (!in_left || by * bl <= lx * bb)
                                && (!in_right || by * br <= rx * bb)
                            {
                                colors[2]
                            } else if in_left
                                && (!in_top || lx * bt < ty * bl)
                                && (!in_bot || lx * bb < by * bl)
                            {
                                colors[3]
                            } else if in_right {
                                colors[1]
                            } else {
                                continue;
                            };
                            if col[3] > 0 {
                                self.blend_px(px, py, col[0], col[1], col[2], col[3]);
                            }
                        }
                        continue;
                    }
                    for px in bx0..bx1 {
                        let lx = px as f32 + 0.5 - x;
                        let rx = (x + w) - (px as f32 + 0.5);
                        let in_left = bl > 0.05 && lx < bl;
                        let in_right = br > 0.05 && rx < br;
                        if !in_top && !in_bot && !in_left && !in_right {
                            continue;
                        }
                        let col = if in_top
                            && (!in_left || ty * bl <= lx * bt)
                            && (!in_right || ty * br <= rx * bt)
                        {
                            colors[0]
                        } else if in_bot
                            && (!in_left || by * bl <= lx * bb)
                            && (!in_right || by * br <= rx * bb)
                        {
                            colors[2]
                        } else if in_left
                            && (!in_top || lx * bt < ty * bl)
                            && (!in_bot || lx * bb < by * bl)
                        {
                            colors[3]
                        } else if in_right {
                            colors[1]
                        } else {
                            continue;
                        };
                        if col[3] > 0 {
                            self.blend_px(px, py, col[0], col[1], col[2], col[3]);
                        }
                    }
                }
                return;
            }
        }

        let r = clamp_radii(radii, w, h);
        let clip = self.current_clip();
        let x0 = (x.floor() as i32).max(clip.x0);
        let y0 = (y.floor() as i32).max(clip.y0);
        let x1 = ((x + w).ceil() as i32).min(clip.x1);
        let y1 = ((y + h).ceil() as i32).min(clip.y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }

        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let hw = w * 0.5;
        let hh = h * 0.5;

        let ix = x + widths[3];
        let iy = y + widths[0];
        let iw = (w - widths[3] - widths[1]).max(0.0);
        let ih = (h - widths[0] - widths[2]).max(0.0);
        let has_hole = iw > 0.0 && ih > 0.0;
        let icx = ix + iw * 0.5;
        let icy = iy + ih * 0.5;
        let ihw = iw * 0.5;
        let ihh = ih * 0.5;
        let ir = clamp_radii(
            [
                (r[0] - widths[0].max(widths[3])).max(0.0),
                (r[1] - widths[0].max(widths[1])).max(0.0),
                (r[2] - widths[2].max(widths[1])).max(0.0),
                (r[3] - widths[2].max(widths[3])).max(0.0),
            ],
            iw.max(0.01),
            ih.max(0.01),
        );
        let ir_max = ir.into_iter().fold(0.0f32, f32::max);
        let flat_margin_l = r[0].max(r[3]).max(widths[3]) + widths[0].max(widths[2]) + 2.0;
        let flat_margin_r = r[1].max(r[2]).max(widths[1]) + widths[0].max(widths[2]) + 2.0;
        let flat_b = ((x + flat_margin_l).ceil() as i32).clamp(x0, x1);
        let flat_e = ((x + w - flat_margin_r).floor() as i32).clamp(flat_b, x1);
        let can_flat = flat_b < flat_e
            && widths[0] + widths[2] + 4.0 < h
            && widths[3] + widths[1] + 4.0 < w;
        // Nested set difference (`outer \ inner`): identically 0 along any zero-width side
        // even at fractional coordinates, avoiding the phantom `(0.5 - d)*(0.5 + d)` seam.
        let border_cov = |d_out: f32, d_in: f32| -> f32 {
            let cov_out = (0.5 - d_out).clamp(0.0, 1.0);
            if !has_hole {
                return cov_out;
            }
            let cov_inside = (0.5 - d_in).clamp(0.0, 1.0);
            (cov_out - cov_inside).max(0.0)
        };

        let pick_color = |px_f: f32, py_f: f32| -> [u8; 4] {
            if uniform_c {
                return colors[0];
            }
            let [bt, br, bb, bl] = widths;
            let mut best_ratio = f32::INFINITY;
            let mut chosen = [0u8; 4];
            if bt > 0.05 {
                let ratio = (py_f - y) / bt;
                if ratio < best_ratio {
                    best_ratio = ratio;
                    chosen = colors[0];
                }
            }
            if br > 0.05 {
                let ratio = ((x + w) - px_f) / br;
                if ratio < best_ratio {
                    best_ratio = ratio;
                    chosen = colors[1];
                }
            }
            if bb > 0.05 {
                let ratio = ((y + h) - py_f) / bb;
                if ratio < best_ratio {
                    best_ratio = ratio;
                    chosen = colors[2];
                }
            }
            if bl > 0.05 {
                let ratio = (px_f - x) / bl;
                if ratio < best_ratio {
                    chosen = colors[3];
                }
            }
            chosen
        };

        for py in y0..y1 {
            let py_f = py as f32 + 0.5;
            // Skip interior pixels strictly inside the inner rounded box (`d_in <= -0.5`).
            let (skip_b, skip_e) = if ihw > 0.5 && ihh > 0.5 {
                interior_span(icx, ihw, ihh, py_f - icy, ir_max, x0, x1)
            } else {
                (x0, x0)
            };

            let flat_top = py_f < cy
                && if uniform_c {
                    py_f <= y + widths[0] + 1.0
                } else {
                    widths[0] > 0.05 && py_f <= y + widths[0]
                };
            let flat_bot = py_f >= cy
                && if uniform_c {
                    py_f >= y + h - widths[2] - 1.0
                } else {
                    widths[2] > 0.05 && py_f >= y + h - widths[2]
                };
            if can_flat && skip_b == skip_e && (flat_top || flat_bot) {
                let probe_x = flat_b as f32 + 0.5;
                let d_out = sdf_rounded_box(probe_x - cx, py_f - cy, hw, hh, r);
                if d_out < 0.5 {
                    let d_in = sdf_rounded_box(probe_x - icx, py_f - icy, ihw, ihh, ir);
                    if d_in > -0.5 {
                        let cov = border_cov(d_out, d_in);
                        if cov > 0.002 {
                            let col = if uniform_c {
                                colors[0]
                            } else if flat_top {
                                colors[0]
                            } else {
                                colors[2]
                            };
                            let a = ((col[3] as f32) * cov).round() as u8;
                            if a > 0 {
                                self.fill_span(flat_b, flat_e, py, [col[0], col[1], col[2], a]);
                            }
                        }
                    }
                }
                for px in (x0..flat_b).chain(flat_e..x1) {
                    let px_f = px as f32 + 0.5;
                    let d_out = sdf_rounded_box(px_f - cx, py_f - cy, hw, hh, r);
                    if d_out >= 0.5 {
                        continue;
                    }
                    let d_in = sdf_rounded_box(px_f - icx, py_f - icy, ihw, ihh, ir);
                    if d_in <= -0.5 {
                        continue;
                    }
                    let cov = border_cov(d_out, d_in);
                    if cov <= 0.002 {
                        continue;
                    }
                    let col = pick_color(px_f, py_f);
                    let a = ((col[3] as f32) * cov).round() as u8;
                    self.blend_px(px, py, col[0], col[1], col[2], a);
                }
                continue;
            }

            for px in (x0..skip_b).chain(skip_e..x1) {
                let px_f = px as f32 + 0.5;
                let d_out = sdf_rounded_box(px_f - cx, py_f - cy, hw, hh, r);
                if d_out >= 0.5 {
                    continue;
                }
                let d_in = if has_hole {
                    let d = sdf_rounded_box(px_f - icx, py_f - icy, ihw, ihh, ir);
                    if d <= -0.5 {
                        continue;
                    }
                    d
                } else {
                    f32::INFINITY
                };
                let cov = border_cov(d_out, d_in);
                if cov <= 0.002 {
                    continue;
                }

                let col = pick_color(px_f, py_f);
                let a = ((col[3] as f32) * cov).round() as u8;
                self.blend_px(px, py, col[0], col[1], col[2], a);
            }
        }
    }

    pub fn draw_line(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        thickness: f32,
        rgba: [u8; 4],
    ) {
        if rgba[3] == 0 || thickness <= 0.0 {
            return;
        }
        let half = thickness * 0.5;
        let pad = half + 1.0;
        let clip = self.current_clip();
        let bx0 = ((x0.min(x1) - pad).floor() as i32).max(clip.x0);
        let by0 = ((y0.min(y1) - pad).floor() as i32).max(clip.y0);
        let bx1 = ((x0.max(x1) + pad).ceil() as i32).min(clip.x1);
        let by1 = ((y0.max(y1) + pad).ceil() as i32).min(clip.y1);
        if bx1 <= bx0 || by1 <= by0 {
            return;
        }
        if let Some(rec) = &mut self.recorder {
            rec.ops.push(PaintOp::Line {
                y0: by0,
                y1: by1,
                lx0: x0,
                ly0: y0,
                lx1: x1,
                ly1: y1,
                thickness,
                rgba,
            });
            return;
        }

        let abx = x1 - x0;
        let aby = y1 - y0;
        let len2 = (abx * abx + aby * aby).max(1e-6);

        for py in by0..by1 {
            let fy = py as f32 + 0.5;
            for px in bx0..bx1 {
                let fx = px as f32 + 0.5;
                let t = (((fx - x0) * abx + (fy - y0) * aby) / len2).clamp(0.0, 1.0);
                let dx = fx - (x0 + t * abx);
                let dy = fy - (y0 + t * aby);
                let dist = (dx * dx + dy * dy).sqrt();
                let cov = (half + 0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.004 {
                    let a = ((rgba[3] as f32) * cov).round() as u8;
                    self.blend_px(px, py, rgba[0], rgba[1], rgba[2], a);
                }
            }
        }
    }

    pub fn stroke_svg_icon(
        &mut self,
        path_d: &str,
        x: f32,
        y: f32,
        size: f32,
        viewbox_size: f32,
        thickness: f32,
        rgba: [u8; 4],
    ) {
        let scale = size / viewbox_size.max(1.0);
        let parsed = cached_svg_path(path_d);
        for (pts, closed) in parsed.iter() {
            if pts.len() < 2 {
                continue;
            }
            let segs = if *closed { pts.len() } else { pts.len() - 1 };
            for i in 0..segs {
                let p0 = pts[i];
                let p1 = pts[(i + 1) % pts.len()];
                self.draw_line(
                    x + p0.0 * scale,
                    y + p0.1 * scale,
                    x + p1.0 * scale,
                    y + p1.1 * scale,
                    thickness,
                    rgba,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_rgba_buffer(
        &mut self,
        x: f32,
        y: f32,
        dst_w: f32,
        dst_h: f32,
        radii: [f32; 4],
        src_rgba: &[u8],
        src_w: u32,
        src_h: u32,
        opacity: f32,
    ) {
        self.draw_rgba_buffer_with_opacity(
            x, y, dst_w, dst_h, radii, src_rgba, src_w, src_h, false, opacity,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_rgba_buffer_with_opacity(
        &mut self,
        x: f32,
        y: f32,
        dst_w: f32,
        dst_h: f32,
        radii: [f32; 4],
        src_rgba: &[u8],
        src_w: u32,
        src_h: u32,
        src_opaque: bool,
        opacity: f32,
    ) {
        if dst_w <= 0.5 || dst_h <= 0.5 || src_w == 0 || src_h == 0 || opacity <= 0.001 {
            return;
        }
        let Some(px_count) = (src_w as usize).checked_mul(src_h as usize) else {
            return;
        };
        if px_count > src_rgba.len() / 4 {
            return;
        }

        let clip = self.current_clip();
        let x0 = (x.floor() as i32).max(clip.x0);
        let y0 = (y.floor() as i32).max(clip.y0);
        let x1 = ((x + dst_w).ceil() as i32).min(clip.x1);
        let y1 = ((y + dst_h).ceil() as i32).min(clip.y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        if let Some(rec) = &mut self.recorder {
            rec.ops.push(PaintOp::RgbaBuffer {
                y0,
                y1,
                x,
                y,
                dst_w,
                dst_h,
                radii,
                data: Arc::from(&src_rgba[..px_count * 4]),
                src_w,
                src_h,
                src_opaque,
                opacity,
            });
            return;
        }

        let has_radius = radii.iter().any(|&r| r > 0.25);
        let r = clamp_radii(radii, dst_w, dst_h);
        let cx = x + dst_w * 0.5;
        let cy = y + dst_h * 0.5;
        let hw = dst_w * 0.5;
        let hh = dst_h * 0.5;
        let opaque_draw = src_opaque && opacity >= 0.999;

        let exact_1to1 = opacity >= 0.999
            && (dst_w - src_w as f32).abs() < 0.05
            && (dst_h - src_h as f32).abs() < 0.05
            && (x - x.round()).abs() < 0.05
            && (y - y.round()).abs() < 0.05;

        if exact_1to1 {
            let ix = x.round() as i32;
            let iy = y.round() as i32;
            let max_radius = r.into_iter().fold(0.0f32, f32::max);
            for py in y0..y1 {
                let sy = py.saturating_sub(iy).clamp(0, src_h as i32 - 1) as usize;
                let (begin, end) = if has_radius {
                    interior_span(cx, hw, hh, py as f32 + 0.5 - cy, max_radius, x0, x1)
                } else {
                    (x0, x1)
                };
                let (begin, end) = self.inner_clip_span(begin, end, py);
                let sx = begin.saturating_sub(ix);
                let n = (end - begin).max(0) as usize;
                let end = if n > 0 && begin >= ix && (sx as usize) + n <= src_w as usize {
                    let s = (sy * src_w as usize + sx as usize) * 4;
                    let d = self.row_offset(py) + begin as usize;
                    if opaque_draw {
                        ferrum_platform::pixels::copy_opaque_rgba_to_bgra(
                            &mut self.pixels[d..d + n],
                            &src_rgba[s..s + n * 4],
                        );
                    } else {
                        ferrum_platform::pixels::composite(
                            &mut self.pixels[d..d + n],
                            &src_rgba[s..s + n * 4],
                        );
                    }
                    end
                } else {
                    begin
                };
                for px in (x0..begin).chain(end..x1) {
                    let sx = (px - ix).clamp(0, src_w as i32 - 1) as usize;
                    let si = (sy * (src_w as usize) + sx) * 4;
                    let a = if has_radius {
                        let cov = (0.5 - sdf_rounded_box(
                            px as f32 + 0.5 - cx,
                            py as f32 + 0.5 - cy,
                            hw,
                            hh,
                            r,
                        ))
                        .clamp(0.0, 1.0);
                        if cov <= 0.002 {
                            continue;
                        }
                        ((src_rgba[si + 3] as f32) * cov).round() as u8
                    } else {
                        src_rgba[si + 3]
                    };
                    self.blend_px(px, py, src_rgba[si], src_rgba[si + 1], src_rgba[si + 2], a);
                }
            }
            return;
        }

        // Reuse scratch buffers across draws to eliminate per-image heap allocations.
        let mut samples = std::mem::take(&mut self.sample_buf);
        samples.clear();
        let inv_dst_w = 1.0 / dst_w;
        let src_w_f = src_w as f32;
        let src_w_max = (src_w - 1) as f32;
        let src_w_last = src_w as usize - 1;
        samples.extend((x0..x1).map(|px| {
            let u = ((px as f32 + 0.5 - x) * inv_dst_w).clamp(0., 1.);
            let fx = (u * src_w_f - 0.5).clamp(0., src_w_max);
            let left = fx.floor() as usize;
            ferrum_platform::pixels::Sample {
                left,
                right: (left + 1).min(src_w_last),
                mix: fx - left as f32,
            }
        }));
        let mut line = std::mem::take(&mut self.row_buf);
        if !opaque_draw {
            line.resize(samples.len() * 4, 0);
        }
        let stride = src_w as usize * 4;
        let max_radius = r.into_iter().fold(0., f32::max);

        for py in y0..y1 {
            let py_f = py as f32 + 0.5;
            let v = ((py_f - y) / dst_h).clamp(0.0, 1.0);
            let fy = (v * (src_h as f32) - 0.5).clamp(0.0, (src_h - 1) as f32);
            let sy0 = fy.floor() as usize;
            let sy1 = (sy0 + 1).min(src_h as usize - 1);
            let ty = fy - sy0 as f32;

            let (begin, end) = if has_radius {
                interior_span(cx, hw, hh, py_f - cy, max_radius, x0, x1)
            } else {
                (x0, x1)
            };
            let (begin, end) = self.inner_clip_span(begin, end, py);
            if begin < end {
                let i = (begin - x0) as usize;
                let n = (end - begin) as usize;
                let dst = self.row_offset(py) + begin as usize;
                if opaque_draw {
                    ferrum_platform::pixels::resample_opaque_to_bgra(
                        &mut self.pixels[dst..dst + n],
                        &src_rgba[sy0 * stride..(sy0 + 1) * stride],
                        &src_rgba[sy1 * stride..(sy1 + 1) * stride],
                        &samples[i..i + n],
                        ty,
                    );
                } else {
                    let row = &mut line[..n * 4];
                    ferrum_platform::pixels::resample(
                        row,
                        &src_rgba[sy0 * stride..(sy0 + 1) * stride],
                        &src_rgba[sy1 * stride..(sy1 + 1) * stride],
                        &samples[i..i + n],
                        ty,
                        opacity,
                    );
                    ferrum_platform::pixels::composite(&mut self.pixels[dst..dst + n], row);
                }
            }
            for px in (x0..begin).chain(end..x1) {
                let px_f = px as f32 + 0.5;
                let mut cov = opacity;
                if has_radius {
                    let d = sdf_rounded_box(px_f - cx, py_f - cy, hw, hh, r);
                    let rcov = (0.5 - d).clamp(0.0, 1.0);
                    if rcov <= 0.002 {
                        continue;
                    }
                    cov *= rcov;
                }

                let tap = samples[(px - x0) as usize];
                let (sx0, sx1, tx) = (tap.left, tap.right, tap.mix);
                let i00 = (sy0 * (src_w as usize) + sx0) * 4;
                let i10 = (sy0 * (src_w as usize) + sx1) * 4;
                let i01 = (sy1 * (src_w as usize) + sx0) * 4;
                let i11 = (sy1 * (src_w as usize) + sx1) * 4;

                let mut c = [0u8; 4];
                for k in 0..4 {
                    let top = src_rgba[i00 + k] as f32 * (1.0 - tx) + src_rgba[i10 + k] as f32 * tx;
                    let bot = src_rgba[i01 + k] as f32 * (1.0 - tx) + src_rgba[i11 + k] as f32 * tx;
                    c[k] = (top * (1.0 - ty) + bot * ty).round() as u8;
                }
                let a = ((c[3] as f32) * cov).round() as u8;
                self.blend_px(px, py, c[0], c[1], c[2], a);
            }
        }
        self.sample_buf = samples;
        self.row_buf = line;
    }

    pub fn draw_image_resource(
        &mut self,
        x: f32,
        y: f32,
        dst_w: f32,
        dst_h: f32,
        radii: [f32; 4],
        resource: &ImageResource,
        opacity: f32,
    ) {
        if dst_w <= 0.5
            || dst_h <= 0.5
            || resource.width == 0
            || resource.height == 0
            || opacity <= 0.001
        {
            return;
        }
        let clip = self.current_clip();
        let x0 = (x.floor() as i32).max(clip.x0);
        let y0 = (y.floor() as i32).max(clip.y0);
        let x1 = ((x + dst_w).ceil() as i32).min(clip.x1);
        let y1 = ((y + dst_h).ceil() as i32).min(clip.y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        if self.recorder.is_some() {
            // Ensure the mip pyramid OnceLock is initialized before concurrent worker replay.
            let _ = resource.for_display_with_opacity(dst_w, dst_h);
            self.recorder
                .as_mut()
                .unwrap()
                .ops
                .push(PaintOp::ImageResource {
                    y0,
                    y1,
                    x,
                    y,
                    dst_w,
                    dst_h,
                    radii,
                    resource: resource.clone(),
                    opacity,
                });
            return;
        }
        let (img, is_opaque) = resource.for_display_with_opacity(dst_w, dst_h);
        self.draw_rgba_buffer_with_opacity(
            x,
            y,
            dst_w,
            dst_h,
            radii,
            &img.data,
            img.width,
            img.height,
            is_opaque,
            opacity,
        );
    }

    pub fn draw_image(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [f32; 4],
        img: &RgbaImage,
        opacity: f32,
    ) {
        self.draw_rgba_buffer(
            x,
            y,
            w,
            h,
            radii,
            &img.data,
            img.width,
            img.height,
            opacity,
        );
    }

    /// Paints a solid `tint_rgba` color masked by the alpha channel of `mask_img`
    /// (CSS `mask-image` / `-webkit-mask-image` monochrome SVG icons).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_masked_image(
        &mut self,
        x: f32,
        y: f32,
        dst_w: f32,
        dst_h: f32,
        mask_img: &RgbaImage,
        tint_rgba: [u8; 4],
    ) {
        self.draw_masked_rgba_slice(
            x,
            y,
            dst_w,
            dst_h,
            &mask_img.data,
            mask_img.width,
            mask_img.height,
            tint_rgba,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_masked_rgba_slice(
        &mut self,
        x: f32,
        y: f32,
        dst_w: f32,
        dst_h: f32,
        mask_rgba: &[u8],
        src_w: u32,
        src_h: u32,
        tint_rgba: [u8; 4],
    ) {
        if dst_w <= 0.5 || dst_h <= 0.5 || src_w == 0 || src_h == 0 || tint_rgba[3] == 0 {
            return;
        }
        let Some(px_count) = (src_w as usize).checked_mul(src_h as usize) else {
            return;
        };
        if px_count > mask_rgba.len() / 4 {
            return;
        }
        let clip = self.current_clip();
        let x0 = (x.floor() as i32).max(clip.x0);
        let y0 = (y.floor() as i32).max(clip.y0);
        let x1 = ((x + dst_w).ceil() as i32).min(clip.x1);
        let y1 = ((y + dst_h).ceil() as i32).min(clip.y1);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        if let Some(rec) = &mut self.recorder {
            rec.ops.push(PaintOp::MaskedImage {
                y0,
                y1,
                x,
                y,
                dst_w,
                dst_h,
                data: Arc::from(&mask_rgba[..px_count * 4]),
                src_w,
                src_h,
                tint_rgba,
            });
            return;
        }
        let sw = src_w as usize;
        let sh = src_h as usize;
        let span_w = (x1 - x0) as usize;
        let mut samples = std::mem::take(&mut self.sample_buf);
        samples.clear();
        let inv_dst_w = 1.0 / dst_w;
        let sw_f = sw as f32;
        let sw_max = (sw - 1) as f32;
        samples.extend((x0..x1).map(|px| {
            let u = (((px as f32 + 0.5) - x) * inv_dst_w).clamp(0.0, 1.0);
            let fx = (u * sw_f - 0.5).clamp(0.0, sw_max);
            let left = fx.floor() as usize;
            ferrum_platform::pixels::Sample {
                left,
                right: (left + 1).min(sw - 1),
                mix: fx - left as f32,
            }
        }));
        let mut mask_row = std::mem::take(&mut self.row_buf);
        mask_row.resize(span_w, 0);
        let dst_stride = self.width as usize;

        for py in y0..y1 {
            let v = (((py as f32 + 0.5) - y) / dst_h).clamp(0.0, 1.0);
            let fy = (v * (sh as f32) - 0.5).clamp(0.0, (sh - 1) as f32);
            let sy0 = fy.floor() as usize;
            let sy1 = (sy0 + 1).min(sh - 1);
            let ty = fy - sy0 as f32;
            let row0 = sy0 * sw;
            let row1 = sy1 * sw;
            let mut any_nonzero = false;
            for (dst_cov, tap) in mask_row[..span_w].iter_mut().zip(&samples) {
                let a00 = mask_rgba[(row0 + tap.left) * 4 + 3] as f32;
                let a10 = mask_rgba[(row0 + tap.right) * 4 + 3] as f32;
                let a01 = mask_rgba[(row1 + tap.left) * 4 + 3] as f32;
                let a11 = mask_rgba[(row1 + tap.right) * 4 + 3] as f32;
                let top = a00 + (a10 - a00) * tap.mix;
                let bot = a01 + (a11 - a01) * tap.mix;
                let cov = (top + (bot - top) * ty).round() as u8;
                *dst_cov = cov;
                any_nonzero |= cov != 0;
            }
            if !any_nonzero {
                continue;
            }
            if self.full_span(x0, x1, py) {
                let base = self.row_offset(py) + x0 as usize;
                ferrum_platform::pixels::glyph(
                    &mut self.pixels[base..],
                    dst_stride,
                    &mask_row[..span_w],
                    span_w,
                    span_w,
                    1,
                    tint_rgba,
                );
            } else {
                for (i, &cov) in mask_row[..span_w].iter().enumerate() {
                    if cov > 0 {
                        let final_a = (((tint_rgba[3] as u32) * (cov as u32) + 127) / 255) as u8;
                        self.blend_px(x0 + i as i32, py, tint_rgba[0], tint_rgba[1], tint_rgba[2], final_a);
                    }
                }
            }
        }
        self.sample_buf = samples;
        self.row_buf = mask_row;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        fonts: &mut FontSystem,
        x: f32,
        baseline_y: f32,
        text: &str,
        family: &str,
        size_px: f32,
        weight: u16,
        italic: bool,
        letter_spacing: f32,
        rgba: [u8; 4],
    ) -> f32 {
        self.draw_run(fonts,x,baseline_y,text,crate::text::shape::Run{
            family,size:size_px,weight,italic,spacing:letter_spacing,features:Default::default(),rtl:None,visual:false,
        },rgba)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_styled_text(&mut self, fonts:&mut FontSystem, x:f32, baseline_y:f32, text:&str,
        style:&ferrum_css::ComputedStyle, zoom:f32, rgba:[u8;4])->f32{
        self.draw_run(fonts,x,baseline_y,text,crate::text::shape::Run{
            family:&style.font_family,size:style.font_size*zoom,weight:style.font_weight,
            italic:style.italic,spacing:style.letter_spacing*zoom,features:style.font_features,
            rtl:Some(style.direction_rtl),visual:style.unicode_bidi.is_override(),
        },rgba)
    }

    fn draw_run(
        &mut self,
        fonts: &mut FontSystem,
        x: f32,
        baseline_y: f32,
        text: &str,
        run: crate::text::shape::Run<'_>,
        rgba: [u8; 4],
    ) -> f32 {
        let clip = self.current_clip();
        if rgba[3] == 0 || text.is_empty() || run.size <= 0.1 || clip.is_empty() {
            return 0.;
        }
        // Conservative vertical clip rejection: skip all glyph lookups & blits
        // for lines completely outside the active clip/dirty strip while still
        // returning the exact run width.
        if baseline_y - run.size * 4.0 > clip.y1 as f32
            || baseline_y + run.size * 2.0 < clip.y0 as f32
        {
            return fonts.measure_run_width(text, run);
        }
        let cull_x0 = clip.x0 as f32 - run.size * 2.0;
        let cull_x1 = clip.x1 as f32 + run.size * 2.0;
        if self.recorder.is_some() {
            let mut glyphs_start = 0usize;
            let mut glyphs_count = 0usize;
            let mut min_y = i32::MAX;
            let mut max_y = i32::MIN;
            let width = fonts.place(text, run, |store, place| {
                if !place.visible {
                    return;
                }
                let pen_x = x + place.x;
                if pen_x + place.advance < cull_x0 || pen_x > cull_x1 {
                    return;
                }
                let base_y_i = (baseline_y + place.y).round() as i32;
                let g = place.raster_arc(store);
                if g.width > 0 && g.height > 0 {
                    let gx0 = (pen_x.round() as i32).saturating_add(g.xmin);
                    let gy0 = base_y_i.saturating_add(g.ymin);
                    let gx1 = gx0.saturating_add(g.width as i32);
                    let gy1 = gy0.saturating_add(g.height as i32);
                    let cx0 = gx0.max(clip.x0);
                    let cy0 = gy0.max(clip.y0);
                    let cx1 = gx1.min(clip.x1);
                    let cy1 = gy1.min(clip.y1);
                    if cx1 > cx0 && cy1 > cy0 {
                        let rec = self.recorder.as_mut().unwrap();
                        if glyphs_count == 0 {
                            glyphs_start = rec.glyph_arena.len();
                        }
                        rec.glyph_arena.push(RecordedGlyph {
                            gx0,
                            gy0,
                            gx1,
                            gy1,
                            glyph: g,
                            rotate: 0,
                        });
                        glyphs_count += 1;
                        min_y = min_y.min(cy0);
                        max_y = max_y.max(cy1);
                    }
                }
            });
            if glyphs_count > 0 {
                let rec = self.recorder.as_mut().unwrap();
                rec.ops.push(PaintOp::GlyphRun {
                    y0: min_y,
                    y1: max_y,
                    start: glyphs_start,
                    len: glyphs_count,
                    rgba,
                });
            }
            return width;
        }
        let no_curves = self.curve_base == self.curves.len();
        fonts.place(text, run, |store, place| {
            if !place.visible {
                return;
            }
            let pen_x = x + place.x;
            if pen_x + place.advance < cull_x0 || pen_x > cull_x1 {
                return;
            }
            let base_y_i = (baseline_y + place.y).round() as i32;
            place.with_raster(store, |g| {
                if g.width > 0 && g.height > 0 {
                    let gx0 = (pen_x.round() as i32).saturating_add(g.xmin);
                    let gy0 = base_y_i.saturating_add(g.ymin);
                    let gx1 = gx0.saturating_add(g.width as i32);
                    let gy1 = gy0.saturating_add(g.height as i32);

                    let cx0 = gx0.max(clip.x0);
                    let cy0 = gy0.max(clip.y0);
                    let cx1 = gx1.min(clip.x1);
                    let cy1 = gy1.min(clip.y1);

                    if cx1 > cx0 && cy1 > cy0 {
                        let gw = g.width as usize;
                        // A convex clip containing the four corners covers the
                        // whole glyph. Curved edges keep per-pixel antialiasing.
                        if no_curves
                            || (self.full_span(cx0, cx1, cy0) && self.full_span(cx0, cx1, cy1 - 1))
                        {
                            let stride = self.width as usize;
                            let base = self.row_offset(cy0) + cx0 as usize;
                            let src = (cy0 - gy0) as usize * gw + (cx0 - gx0) as usize;
                            ferrum_platform::pixels::glyph(
                                &mut self.pixels[base..],
                                stride,
                                &g.bitmap[src..],
                                gw,
                                (cx1 - cx0) as usize,
                                (cy1 - cy0) as usize,
                                rgba,
                            );
                            return;
                        }
                        for py in cy0..cy1 {
                            let sy = (py - gy0) as usize;
                            for px in cx0..cx1 {
                                let sx = (px - gx0) as usize;
                                let cov = g.bitmap[sy * gw + sx];
                                if cov > 0 {
                                    let a = (((rgba[3] as u32) * (cov as u32) + 127) / 255) as u8;
                                    self.blend_px(px, py, rgba[0], rgba[1], rgba[2], a);
                                }
                            }
                        }
                    }
                }
            });
        })
    }

    /// Draws one vertical writing-mode text run inside `[x, x + col_width)`.
    /// Rotated runs are shaped horizontally and blitted 90° clockwise so the
    /// glyph tops face right (or 90° counterclockwise for `sideways-lr` so the
    /// tops face left); upright runs stack grapheme clusters vertically
    /// centered in the column. Returns the total inline advance in device px.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_vertical_styled_text(
        &mut self,
        fonts: &mut FontSystem,
        x: f32,
        y: f32,
        col_width: f32,
        text: &str,
        style: &ferrum_css::ComputedStyle,
        zoom: f32,
        rgba: [u8; 4],
        rotated: bool,
        counterclockwise: bool,
    ) -> f32 {
        let size = style.font_size * zoom;
        if rgba[3] == 0 || text.is_empty() || size <= 0.1 {
            return 0.0;
        }
        let clip = self.current_clip();
        if clip.is_empty() {
            return 0.0;
        }
        let (asc, _desc) = fonts.font_vertical_metrics(
            &style.font_family,
            size,
            style.font_weight,
            style.italic,
        );
        if !rotated {
            let advances = (style.font_size + style.letter_spacing).max(0.0) * zoom;
            let bounds: Vec<usize> = crate::text::grapheme_boundaries(text).collect();
            let mut pen_y = y;
            let mut total = 0.0;
            for w in bounds.windows(2) {
                let cluster = &text[w[0]..w[1]];
                if cluster.is_empty() {
                    continue;
                }
                let cw = fonts.measure_text(
                    cluster,
                    &style.font_family,
                    size,
                    style.font_weight,
                    style.italic,
                    style.letter_spacing * zoom,
                );
                let cx = x + (col_width - cw) * 0.5;
                self.draw_styled_text(fonts, cx, pen_y + asc, cluster, style, zoom, rgba);
                pen_y += advances;
                total += advances;
            }
            return total;
        }
        let run = crate::text::shape::Run {
            family: &style.font_family,
            size,
            weight: style.font_weight,
            italic: style.italic,
            spacing: style.letter_spacing * zoom,
            features: style.font_features,
            rtl: Some(style.direction_rtl),
            visual: style.unicode_bidi.is_override(),
        };
        // Mirror the horizontal row range `[0, col_width)` into pixel indices
        // `[x, x + col_width - 1]` so rotated glyphs stay inside the column box.
        let base_x_i = if counterclockwise {
            (x + asc).round() as i32
        } else {
            (x + col_width - asc - 1.0).round() as i32
        };
        let rot_mode = if counterclockwise { 2u8 } else { 1u8 };
        if self.recorder.is_some() {
            let mut glyphs_start = 0usize;
            let mut glyphs_count = 0usize;
            let mut min_y = i32::MAX;
            let mut max_y = i32::MIN;
            let width = fonts.place(text, run, |store, place| {
                if !place.visible {
                    return;
                }
                let g = place.raster_arc(store);
                if g.width == 0 || g.height == 0 {
                    return;
                }
                let py = place.y.round() as i32;
                let gh = g.height as i32;
                let gw = g.width as i32;
                let (gx0, gy0) = if counterclockwise {
                    let pen_y_rel = place.x.round() as i32;
                    (
                        base_x_i + py + g.ymin,
                        -pen_y_rel - g.xmin - gw + 1,
                    )
                } else {
                    let pen_y_i = (y + place.x).round() as i32;
                    (
                        base_x_i - (py + g.ymin + gh - 1),
                        pen_y_i + g.xmin,
                    )
                };
                let gx1 = gx0 + gh;
                let gy1 = gy0 + gw;
                let cx0 = gx0.max(clip.x0);
                let cx1 = gx1.min(clip.x1);
                if cx1 <= cx0 {
                    return;
                }
                let rec = self.recorder.as_mut().unwrap();
                if glyphs_count == 0 {
                    glyphs_start = rec.glyph_arena.len();
                }
                rec.glyph_arena.push(RecordedGlyph {
                    gx0,
                    gy0,
                    gx1,
                    gy1,
                    glyph: g,
                    rotate: rot_mode,
                });
                glyphs_count += 1;
                if !counterclockwise {
                    let cy0 = gy0.max(clip.y0);
                    let cy1 = gy1.min(clip.y1);
                    if cy1 > cy0 {
                        min_y = min_y.min(cy0);
                        max_y = max_y.max(cy1);
                    }
                }
            });
            if glyphs_count > 0 {
                let rec = self.recorder.as_mut().unwrap();
                if counterclockwise {
                    let end_y_i = (y + width).round() as i32;
                    let mut write_idx = glyphs_start;
                    for read_idx in glyphs_start..glyphs_start + glyphs_count {
                        let (cy0, cy1) = {
                            let rg = &mut rec.glyph_arena[read_idx];
                            rg.gy0 += end_y_i;
                            rg.gy1 += end_y_i;
                            (rg.gy0.max(clip.y0), rg.gy1.min(clip.y1))
                        };
                        if cy1 > cy0 {
                            min_y = min_y.min(cy0);
                            max_y = max_y.max(cy1);
                            if write_idx != read_idx {
                                rec.glyph_arena.swap(write_idx, read_idx);
                            }
                            write_idx += 1;
                        }
                    }
                    rec.glyph_arena.truncate(write_idx);
                    glyphs_count = write_idx - glyphs_start;
                }
                if glyphs_count > 0 {
                    rec.ops.push(PaintOp::GlyphRun {
                        y0: min_y,
                        y1: max_y,
                        start: glyphs_start,
                        len: glyphs_count,
                        rgba,
                    });
                }
            }
            return width;
        }
        let end_y_i = if counterclockwise {
            (y + fonts.measure_run_width(text, run)).round() as i32
        } else {
            0
        };
        fonts.place(text, run, |store, place| {
            if !place.visible {
                return;
            }
            let pen_y_i = (y + place.x).round() as i32;
            let pen_y_rel = place.x.round() as i32;
            let py = place.y.round() as i32;
            place.with_raster(store, |g| {
                if g.width == 0 || g.height == 0 {
                    return;
                }
                let gw = g.width as i32;
                let gh = g.height as i32;
                let src_w = gw as usize;
                for sy in 0..gh {
                    let dest_x = if counterclockwise {
                        base_x_i + (py + g.ymin + sy)
                    } else {
                        base_x_i - (py + g.ymin + sy)
                    };
                    if dest_x < clip.x0 || dest_x >= clip.x1 {
                        continue;
                    }
                    let row = sy as usize * src_w;
                    for sx in 0..gw {
                        let dest_y = if counterclockwise {
                            end_y_i - (pen_y_rel + g.xmin + sx)
                        } else {
                            pen_y_i + g.xmin + sx
                        };
                        if dest_y < clip.y0 || dest_y >= clip.y1 {
                            continue;
                        }
                        let cov = g.bitmap[row + sx as usize];
                        if cov > 0 {
                            let a = (((rgba[3] as u32) * (cov as u32) + 127) / 255) as u8;
                            self.blend_px(dest_x, dest_y, rgba[0], rgba[1], rgba[2], a);
                        }
                    }
                }
            });
        })
    }

    fn replay_glyph_run(&mut self, glyphs: &[RecordedGlyph], rgba: [u8; 4]) {
        let clip = self.current_clip();
        if clip.is_empty() || rgba[3] == 0 {
            return;
        }
        let no_curves = self.curve_base == self.curves.len();
        let stride = self.width as usize;
        for rg in glyphs {
            let cx0 = rg.gx0.max(clip.x0);
            let cy0 = rg.gy0.max(clip.y0);
            let cx1 = rg.gx1.min(clip.x1);
            let cy1 = rg.gy1.min(clip.y1);
            if cx1 > cx0 && cy1 > cy0 {
                let g = &rg.glyph;
                let gw = g.width as usize;
                let gh = g.height as usize;
                if rg.rotate != 0 {
                    if gw == 0 || gh == 0 {
                        continue;
                    }
                    let ccw = rg.rotate == 2;
                    for py in cy0..cy1 {
                        let dy = (py - rg.gy0) as usize;
                        if dy >= gw {
                            continue;
                        }
                        for px in cx0..cx1 {
                            let dx = (px - rg.gx0) as usize;
                            if dx >= gh {
                                continue;
                            }
                            let (sx, sy) = if ccw {
                                (gw - 1 - dy, dx)
                            } else {
                                (dy, gh - 1 - dx)
                            };
                            let cov = g.bitmap[sy * gw + sx];
                            if cov > 0 {
                                let a = (((rgba[3] as u32) * (cov as u32) + 127) / 255) as u8;
                                self.blend_px(px, py, rgba[0], rgba[1], rgba[2], a);
                            }
                        }
                    }
                    continue;
                }
                if no_curves
                    || (self.full_span(cx0, cx1, cy0) && self.full_span(cx0, cx1, cy1 - 1))
                {
                    let base = self.row_offset(cy0) + cx0 as usize;
                    let src = (cy0 - rg.gy0) as usize * gw + (cx0 - rg.gx0) as usize;
                    ferrum_platform::pixels::glyph(
                        &mut self.pixels[base..],
                        stride,
                        &g.bitmap[src..],
                        gw,
                        (cx1 - cx0) as usize,
                        (cy1 - cy0) as usize,
                        rgba,
                    );
                    continue;
                }
                for py in cy0..cy1 {
                    let sy = (py - rg.gy0) as usize;
                    for px in cx0..cx1 {
                        let sx = (px - rg.gx0) as usize;
                        let cov = g.bitmap[sy * gw + sx];
                        if cov > 0 {
                            let a = (((rgba[3] as u32) * (cov as u32) + 127) / 255) as u8;
                            self.blend_px(px, py, rgba[0], rgba[1], rgba[2], a);
                        }
                    }
                }
            }
        }
    }
}

#[inline]
pub fn pack_bgra(r: u8, g: u8, b: u8, a: u8) -> u32 {
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

fn interior_span(cx:f32,hw:f32,hh:f32,fy:f32,radius:f32,x0:i32,x1:i32)->(i32,i32){
    let dy=hh-fy.abs();
    if dy<0.51 {return (x0,x0);}
    let inset=if dy>radius+0.5 {1.}else{radius+1.};
    let begin=((cx-hw+inset).ceil() as i32).clamp(x0,x1);
    let end=((cx+hw-inset).floor() as i32).clamp(begin,x1);
    (begin,end)
}

fn clamp_radii(mut r: [f32; 4], w: f32, h: f32) -> [f32; 4] {
    let max_r = (w.min(h) * 0.5).max(0.0);
    for v in &mut r {
        *v = v.clamp(0.0, max_r);
    }
    r
}

/// Exact SDF of a rounded box centered at `(0, 0)` with half-extents `(hw, hh)`
/// and corner radii `[tl, tr, br, bl]`.
#[inline]
fn sdf_rounded_box(px: f32, py: f32, hw: f32, hh: f32, r: [f32; 4]) -> f32 {
    let radius = if px >= 0.0 {
        if py < 0.0 { r[1] } else { r[2] }
    } else if py < 0.0 {
        r[0]
    } else {
        r[3]
    };
    let qx = px.abs() - hw + radius;
    let qy = py.abs() - hh + radius;
    let out_x = qx.max(0.0);
    let out_y = qy.max(0.0);
    (out_x * out_x + out_y * out_y).sqrt() + qx.max(qy).min(0.0) - radius
}

fn sample_gradient_stops(stops: &[(f32, [u8; 4])], t: f32) -> [u8; 4] {
    if stops.len() == 1 || t <= stops[0].0 {
        return stops[0].1;
    }
    let last = stops[stops.len() - 1];
    if t >= last.0 {
        return last.1;
    }
    for pair in stops.windows(2) {
        let (t0, c0) = pair[0];
        let (t1, c1) = pair[1];
        if t >= t0 && t <= t1 {
            let span = (t1 - t0).max(1e-5);
            let f = ((t - t0) / span).clamp(0.0, 1.0);
            return [
                (c0[0] as f32 * (1.0 - f) + c1[0] as f32 * f).round() as u8,
                (c0[1] as f32 * (1.0 - f) + c1[1] as f32 * f).round() as u8,
                (c0[2] as f32 * (1.0 - f) + c1[2] as f32 * f).round() as u8,
                (c0[3] as f32 * (1.0 - f) + c1[3] as f32 * f).round() as u8,
            ];
        }
    }
    last.1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_box_shadow_matches_per_pixel_sdf_reference() {
        let mut fast = Painter::new(160, 120);
        let mut reference = Painter::new(160, 120);
        fast.clear([240, 242, 246, 255]);
        reference.clear([240, 242, 246, 255]);

        let (x, y, w, h) = (30.0f32, 28.0f32, 92.0f32, 54.0f32);
        let radii = [12.0, 8.0, 10.0, 6.0];
        let (ox, oy, blur, spread) = (2.0f32, 5.0f32, 12.0f32, 1.0f32);
        let rgba = [15u8, 23, 42, 110];

        fast.draw_box_shadow(x, y, w, h, radii, ox, oy, blur, spread, rgba);

        let sx = x + ox - spread;
        let sy = y + oy - spread;
        let sw = (w + spread * 2.0).max(1.0);
        let sh = (h + spread * 2.0).max(1.0);
        let sr = clamp_radii(
            [
                (radii[0] + spread).max(0.0),
                (radii[1] + spread).max(0.0),
                (radii[2] + spread).max(0.0),
                (radii[3] + spread).max(0.0),
            ],
            sw,
            sh,
        );
        let orig_r = clamp_radii(radii, w, h);
        let blur_eff = blur.max(0.5);
        for py in 0..120 {
            let py_f = py as f32 + 0.5;
            for px in 0..160 {
                let px_f = px as f32 + 0.5;
                if sdf_rounded_box(px_f - (x + w * 0.5), py_f - (y + h * 0.5), w * 0.5, h * 0.5, orig_r) < -0.5 {
                    continue;
                }
                let sd = sdf_rounded_box(px_f - (sx + sw * 0.5), py_f - (sy + sh * 0.5), sw * 0.5, sh * 0.5, sr);
                let u = ((blur_eff * 1.2 - sd) / (blur_eff * 1.7)).clamp(0.0, 1.0);
                let falloff = u * u * (3.0 - 2.0 * u);
                if falloff > 0.004 {
                    let a = ((rgba[3] as f32) * falloff).round() as u8;
                    reference.blend_px(px, py, rgba[0], rgba[1], rgba[2], a);
                }
            }
        }
        for (i, (&a, &b)) in fast.pixels.iter().zip(&reference.pixels).enumerate() {
            let [ab, ag, ar, aa] = a.to_le_bytes();
            let [bb, bg, br, ba] = b.to_le_bytes();
            assert!(
                ab.abs_diff(bb) <= 1 && ag.abs_diff(bg) <= 1 && ar.abs_diff(br) <= 1 && aa.abs_diff(ba) <= 1,
                "shadow mismatch at px {}: fast={:?} ref={:?}",
                i,
                [ar, ag, ab, aa],
                [br, bg, bb, ba]
            );
        }
    }

    #[test]
    fn fast_rounded_and_square_borders_match_reference() {
        // 1. Rounded border with uniform & non-uniform colors
        for colors in [
            [[30, 80, 200, 220]; 4],
            [[220, 30, 30, 255], [30, 180, 60, 255], [30, 60, 220, 255], [200, 140, 20, 255]],
        ] {
            let mut fast = Painter::new(140, 100);
            let mut reference = Painter::new(140, 100);
            fast.clear([255; 4]);
            reference.clear([255; 4]);
            let (x, y, w, h) = (12.0f32, 10.0f32, 112.0f32, 76.0f32);
            let radii = [10.0, 14.0, 8.0, 6.0];
            let widths = [3.0, 2.0, 4.0, 2.5];
            fast.stroke_rounded_border(x, y, w, h, radii, widths, colors);

            let r = clamp_radii(radii, w, h);
            let ix = x + widths[3];
            let iy = y + widths[0];
            let iw = (w - widths[3] - widths[1]).max(0.0);
            let ih = (h - widths[0] - widths[2]).max(0.0);
            let ir = clamp_radii(
                [
                    (r[0] - widths[0].max(widths[3])).max(0.0),
                    (r[1] - widths[0].max(widths[1])).max(0.0),
                    (r[2] - widths[2].max(widths[1])).max(0.0),
                    (r[3] - widths[2].max(widths[3])).max(0.0),
                ],
                iw.max(0.01),
                ih.max(0.01),
            );
            for py in 0..100 {
                let py_f = py as f32 + 0.5;
                for px in 0..140 {
                    let px_f = px as f32 + 0.5;
                    let d_out = sdf_rounded_box(px_f - (x + w * 0.5), py_f - (y + h * 0.5), w * 0.5, h * 0.5, r);
                    if d_out >= 0.5 { continue; }
                    let d_in = sdf_rounded_box(px_f - (ix + iw * 0.5), py_f - (iy + ih * 0.5), iw * 0.5, ih * 0.5, ir);
                    if d_in <= -0.5 { continue; }
                    let cov = ((0.5 - d_out).clamp(0.0, 1.0) - (0.5 - d_in).clamp(0.0, 1.0)).max(0.0);
                    if cov <= 0.002 { continue; }
                    let mut best = f32::INFINITY;
                    let mut col = [0u8; 4];
                    for (side, ratio) in [
                        (0, (py_f - y) / widths[0]),
                        (1, (x + w - px_f) / widths[1]),
                        (2, (y + h - py_f) / widths[2]),
                        (3, (px_f - x) / widths[3]),
                    ] {
                        if ratio < best {
                            best = ratio;
                            col = colors[side];
                        }
                    }
                    let a = ((col[3] as f32) * cov).round() as u8;
                    reference.blend_px(px, py, col[0], col[1], col[2], a);
                }
            }
            assert_eq!(fast.pixels, reference.pixels);
        }

        // 2. Square uniform border leaves interior completely untouched and paints crisp 2px edges
        let mut p = Painter::new(60, 40);
        p.clear([255, 255, 255, 255]);
        p.stroke_rounded_border(10.0, 8.0, 40.0, 24.0, [0.0; 4], [2.0; 4], [[10, 20, 30, 255]; 4]);
        let border = pack_bgra(10, 20, 30, 255);
        let white = pack_bgra(255, 255, 255, 255);
        assert_eq!(p.pixels[8 * 60 + 10], border);
        assert_eq!(p.pixels[9 * 60 + 25], border);
        assert_eq!(p.pixels[10 * 60 + 25], white);
        assert_eq!(p.pixels[20 * 60 + 11], border);
        assert_eq!(p.pixels[20 * 60 + 12], white);
        assert_eq!(p.pixels[31 * 60 + 49], border);
    }

    #[test]
    fn rounded_border_zero_width_sides_have_no_phantom_seam_at_fractional_coords() {
        let white = pack_bgra(255, 255, 255, 255);
        let blue = [26, 115, 232, 255];

        // Open left side (like Material notched-outline trailing segment `.tNASEf`) at fractional x.
        let mut p = Painter::new(120, 80);
        p.clear([255, 255, 255, 255]);
        p.stroke_rounded_border(
            30.35,
            12.45,
            60.0,
            50.0,
            [0.0, 4.0, 4.0, 0.0],
            [2.0, 2.0, 2.0, 0.0],
            [blue; 4],
        );
        for py in 16..58 {
            for px in 28..35 {
                assert_eq!(
                    p.pixels[py * 120 + px],
                    white,
                    "zero-width left side must not paint phantom hairline at ({px}, {py})"
                );
            }
        }

        // Open right side (`.YhhY8`) at fractional x + w.
        let mut p = Painter::new(120, 80);
        p.clear([255, 255, 255, 255]);
        p.stroke_rounded_border(
            20.35,
            12.45,
            12.0,
            50.0,
            [4.0, 0.0, 0.0, 4.0],
            [2.0, 0.0, 2.0, 2.0],
            [blue; 4],
        );
        for py in 16..58 {
            for px in 30..36 {
                assert_eq!(
                    p.pixels[py * 120 + px],
                    white,
                    "zero-width right side must not paint phantom hairline at ({px}, {py})"
                );
            }
        }

        // Open top and bottom sides (hits `can_flat` span fast path) at fractional y.
        let mut p = Painter::new(120, 80);
        p.clear([255, 255, 255, 255]);
        p.stroke_rounded_border(
            10.25,
            14.35,
            90.0,
            40.0,
            [0.0, 0.0, 4.0, 4.0],
            [0.0, 2.0, 2.0, 2.0],
            [blue; 4],
        );
        for py in 12..18 {
            for px in 20..90 {
                assert_eq!(
                    p.pixels[py * 120 + px],
                    white,
                    "zero-width top side must not paint phantom horizontal line at ({px}, {py})"
                );
            }
        }
    }

    #[test]
    fn notched_outline_segments_align_bottom_border_at_fractional_y_and_zoom() {
        let white = pack_bgra(255, 255, 255, 255);
        let blue = [26, 115, 232, 255];

        for bw in [2.0f32, 2.5f32] {
            let mut p = Painter::new(220, 100);
            p.clear([255, 255, 255, 255]);
            let y = 20.5f32;
            let h = 56.0f32;
            let seam_l = 30.0f32;
            let seam_r = 120.35f32;
            // Leading (rounded left, open right)
            p.stroke_rounded_border(
                10.0,
                y,
                seam_l - 10.0,
                h,
                [4.0, 0.0, 0.0, 4.0],
                [bw, 0.0, bw, bw],
                [blue; 4],
            );
            // Notch (square, bottom-only, shifted up via negative margin-top)
            p.stroke_rounded_border(
                seam_l,
                y - 6.0,
                seam_r - seam_l,
                h + 6.0,
                [0.0; 4],
                [0.0, 0.0, bw, 0.0],
                [blue; 4],
            );
            // Trailing (rounded right, open left)
            p.stroke_rounded_border(
                seam_r,
                y,
                200.0 - seam_r,
                h,
                [0.0, 4.0, 4.0, 0.0],
                [bw, bw, bw, 0.0],
                [blue; 4],
            );

            // Interior along the fractional seam must remain pure white.
            for py in 26..70 {
                for px in 118..123 {
                    assert_eq!(
                        p.pixels[py * 220 + px],
                        white,
                        "bw={bw}: unexpected interior seam pixel at ({px}, {py})"
                    );
                }
            }
            // Bottom border rows must match bit-for-bit across all 3 segments (no 0.5px step).
            for py in 72..80 {
                let lead_px = p.pixels[py * 220 + 20];
                let notch_px = p.pixels[py * 220 + 75];
                let trail_px = p.pixels[py * 220 + 160];
                assert_eq!(
                    lead_px, notch_px,
                    "bw={bw}: leading vs notch bottom border mismatch at row y={py}"
                );
                assert_eq!(
                    notch_px, trail_px,
                    "bw={bw}: notch vs trailing bottom border mismatch at row y={py}"
                );
            }
        }
    }

    #[test]
    fn solid_rounded_border_without_hole_and_transparent_css_triangle() {
        let white = pack_bgra(255, 255, 255, 255);
        let red = [255, 0, 0, 255];
        let transparent = [0, 0, 0, 0];

        // Border covering the entire box (no inner hole) must not carve a 50% dimple at the center.
        let mut p = Painter::new(40, 40);
        p.clear([255, 255, 255, 255]);
        p.stroke_rounded_border(10.0, 10.0, 10.0, 10.0, [2.0; 4], [5.0; 4], [red; 4]);
        assert_eq!(p.pixels[15 * 40 + 15], pack_bgra(255, 0, 0, 255));

        // CSS triangle: border-left/right transparent, border-bottom red -> must miter diagonally.
        let mut t = Painter::new(40, 40);
        t.clear([255, 255, 255, 255]);
        t.stroke_rounded_border(
            10.0,
            10.0,
            20.0,
            10.0,
            [0.0; 4],
            [0.0, 10.0, 10.0, 10.0],
            [transparent, transparent, red, transparent],
        );
        assert_eq!(t.pixels[10 * 40 + 10], white, "top-left corner of CSS triangle must stay transparent");
        assert_eq!(t.pixels[10 * 40 + 29], white, "top-right corner of CSS triangle must stay transparent");
        assert_eq!(t.pixels[19 * 40 + 20], pack_bgra(255, 0, 0, 255), "bottom center of CSS triangle must be red");
    }

    #[test]
    fn tall_box_shadow_vertical_avx2_band_matches_sdf_reference_bit_exact() {
        let mut fast = Painter::new(180, 220);
        let mut reference = Painter::new(180, 220);
        fast.clear([245, 247, 250, 255]);
        reference.clear([245, 247, 250, 255]);

        let (x, y, w, h) = (36.0f32, 24.0f32, 104.0f32, 168.0f32);
        let radii = [12.0, 12.0, 12.0, 12.0];
        let (ox, oy, blur, spread) = (4.0f32, 6.0f32, 14.0f32, 2.0f32);
        let rgba = [15u8, 23, 42, 128];

        fast.draw_box_shadow(x, y, w, h, radii, ox, oy, blur, spread, rgba);

        let sx = x + ox - spread;
        let sy = y + oy - spread;
        let sw = (w + spread * 2.0).max(1.0);
        let sh = (h + spread * 2.0).max(1.0);
        let sr = clamp_radii(
            [
                (radii[0] + spread).max(0.0),
                (radii[1] + spread).max(0.0),
                (radii[2] + spread).max(0.0),
                (radii[3] + spread).max(0.0),
            ],
            sw,
            sh,
        );
        let orig_r = clamp_radii(radii, w, h);
        let blur_eff = blur.max(0.5);
        for py in 0..220 {
            let py_f = py as f32 + 0.5;
            for px in 0..180 {
                let px_f = px as f32 + 0.5;
                if sdf_rounded_box(
                    px_f - (x + w * 0.5),
                    py_f - (y + h * 0.5),
                    w * 0.5,
                    h * 0.5,
                    orig_r,
                ) < -0.5
                {
                    continue;
                }
                let sd = sdf_rounded_box(
                    px_f - (sx + sw * 0.5),
                    py_f - (sy + sh * 0.5),
                    sw * 0.5,
                    sh * 0.5,
                    sr,
                );
                let u = ((blur_eff * 1.2 - sd) / (blur_eff * 1.7)).clamp(0.0, 1.0);
                let falloff = u * u * (3.0 - 2.0 * u);
                if falloff > 0.004 {
                    let a = ((rgba[3] as f32) * falloff).round() as u8;
                    reference.blend_px(px, py, rgba[0], rgba[1], rgba[2], a);
                }
            }
        }
        assert_eq!(fast.pixels, reference.pixels);
    }

    #[test]
    fn punch_transparent_rect_honors_rounded_clip_without_fringe() {
        let mut p = Painter::new(80, 60);
        let bg = pack_bgra(200, 100, 50, 255);
        p.clear([200, 100, 50, 255]);
        p.push_rounded_clip(10.0, 8.0, 60.0, 44.0, [12.0; 4]);
        p.clear_rect(10.0, 8.0, 60.0, 44.0);
        p.pop_clip();

        // Center of video hole is fully transparent `0x0000_0000`
        assert_eq!(p.pixels[30 * 80 + 40], 0);
        // Outside clip and far outer rounded corner stay opaque background
        assert_eq!(p.pixels[0], bg);
        assert_eq!(p.pixels[8 * 80 + 10], bg);
        // Every pixel inside the rounded arc must be valid premultiplied BGRA (r,g,b <= a)
        for &px in &p.pixels {
            let [b, g, r, a] = px.to_le_bytes();
            assert!(r <= a && g <= a && b <= a, "non-premul fringe pixel {:?}", [r, g, b, a]);
        }
        // Verify at least one anti-aliased partial-alpha pixel exists on the corner arc
        assert!(p.pixels.iter().any(|&px| {
            let a = px >> 24;
            a > 0 && a < 255
        }));
    }

    #[test]
    fn scroll_rect_y_shifts_viewport_subrect_in_place() {
        let mut p = Painter::new(40, 20);
        for y in 0..20usize {
            for x in 0..40usize {
                p.pixels[y * 40 + x] = pack_bgra(x as u8, y as u8, 128, 255);
            }
        }
        // Shift subrect [4..36) x [2..18) UP by 3 rows (scroll down)
        p.scroll_rect_y(4, 2, 32, 16, 3);
        // Top header rows untouched
        assert_eq!(p.pixels[1 * 40 + 10], pack_bgra(10, 1, 128, 255));
        // Row 2 inside subrect now holds former row 5
        assert_eq!(p.pixels[2 * 40 + 10], pack_bgra(10, 5, 128, 255));
        // Columns outside subrect untouched
        assert_eq!(p.pixels[2 * 40 + 2], pack_bgra(2, 2, 128, 255));
        assert_eq!(p.pixels[2 * 40 + 38], pack_bgra(38, 2, 128, 255));
    }
}
