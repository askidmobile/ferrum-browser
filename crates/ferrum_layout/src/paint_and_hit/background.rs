//! Backgrounds use two independent rectangles. Size and position each
//! image against its origin, then paint the pattern through its own clip.
use super::{ComputedStyle, PaintWebpageParams, Painter, Rect};
use crate::box_model::EdgeSizes;
use ferrum_css::{BackgroundLayerImage, BgBox, BgDim, BgPattern, BgPos, BgRepeat, BgSize};
use ferrum_image::ImageResource;

struct Boxes {
    bounds: Rect,
    radii: [f32; 4],
    border: EdgeSizes,
    padding: EdgeSizes,
    zoom: f32,
}

impl Boxes {
    fn area(&self, which: BgBox) -> (Rect, [f32; 4]) {
        let b = self.bounds;
        if which == BgBox::Border {
            return (b, self.radii);
        }
        let pad = if which == BgBox::Content {
            self.padding
        } else {
            EdgeSizes::default()
        };
        let l = (self.border.left + pad.left) * self.zoom;
        let t = (self.border.top + pad.top) * self.zoom;
        let r = (self.border.right + pad.right) * self.zoom;
        let d = (self.border.bottom + pad.bottom) * self.zoom;
        let inner = Rect {
            x: b.x + l,
            y: b.y + t,
            width: (b.width - l - r).max(0.),
            height: (b.height - t - d).max(0.),
        };
        let limit = b.width.min(b.height) * 0.5;
        let inset = [l.max(t), r.max(t), r.max(d), l.max(d)];
        let radii = std::array::from_fn(|i| (self.radii[i].min(limit) - inset[i]).max(0.));
        (inner, radii)
    }
}

fn dimension(d: BgDim, available: f32, zoom: f32) -> Option<f32> {
    Some(match d {
        BgDim::Auto => return None,
        BgDim::Px(px) => px * zoom,
        BgDim::Percent(p) => available * (p / 100.),
        BgDim::Calc { px, percent } => (px * zoom + available * (percent / 100.)).max(0.),
    })
}

/// A gradient has neither intrinsic dimensions nor an aspect ratio.
/// For cover, one non-zero side of the positioning area is sufficient
/// when the image has a natural ratio (CSS Backgrounds §2.9).
fn tile_size(
    area: Rect,
    intrinsic: Option<(f32, f32)>,
    size: BgSize,
    modes: [BgRepeat; 2],
    zoom: f32,
) -> Option<(f32, f32)> {
    let (aw, ah) = (area.width, area.height);
    let (iw, ih) = intrinsic.unwrap_or((aw, ah));
    if intrinsic.is_some() && !(iw > 0. && ih > 0.) {
        return None;
    }
    let (mut w, mut h) = match size {
        BgSize::Auto => (iw, ih),
        BgSize::Cover | BgSize::Contain if intrinsic.is_none() => (aw, ah),
        BgSize::Cover | BgSize::Contain => {
            let scale = if size == BgSize::Cover {
                (aw / iw).max(ah / ih)
            } else {
                (aw / iw).min(ah / ih)
            };
            (iw * scale, ih * scale)
        }
        BgSize::Dims(x, y) => {
            let w = dimension(x, aw, zoom);
            let h = dimension(y, ah, zoom);
            match (w, h) {
                (Some(w), None) if intrinsic.is_some() => (w, w * ih / iw),
                (None, Some(h)) if intrinsic.is_some() => (h * iw / ih, h),
                _ => (w.unwrap_or(iw), h.unwrap_or(ih)),
            }
        }
    };
    if !(w > 0. && h > 0. && w.is_finite() && h.is_finite()) {
        return None;
    }
    let [round_x, round_y] = modes.map(|m| m == BgRepeat::Round);
    if round_x {
        w = aw / (aw / w).round().max(1.);
    }
    if round_y {
        h = ah / (ah / h).round().max(1.);
    }
    if intrinsic.is_some() && round_x != round_y {
        if round_x && matches!(size, BgSize::Auto | BgSize::Dims(_, BgDim::Auto)) {
            h = w * ih / iw;
        }
        if round_y && matches!(size, BgSize::Auto | BgSize::Dims(BgDim::Auto, _)) {
            w = h * iw / ih;
        }
    }
    (w > 0. && h > 0. && w.is_finite() && h.is_finite()).then_some((w, h))
}

#[derive(Clone, Copy)]
struct Axis {
    start: f32,
    size: f32,
    step: Option<f32>,
}

impl Axis {
    fn new(origin: f32, span: f32, size: f32, pos: BgPos, mode: BgRepeat, z: f32) -> Self {
        if mode == BgRepeat::Space {
            let count = (span / size).floor();
            if count >= 2. {
                return Self {
                    start: origin,
                    size,
                    step: Some(((span - size) / (count - 1.)).max(size)),
                };
            }
        }
        let offset = match pos {
            BgPos::Ratio(r) => (span - size) * r,
            BgPos::Px(px) => px * z,
            BgPos::Calc { px, ratio } => px * z + (span - size) * ratio,
        };
        Self {
            start: origin + offset,
            size,
            step: matches!(mode, BgRepeat::Repeat | BgRepeat::Round).then_some(size),
        }
    }
    fn covers(self, start: f32, length: f32) -> bool {
        self.step.is_some_and(|v| v <= self.size)
            || (self.start <= start && self.start + self.size >= start + length)
    }
    fn sample(self, coordinate: f32) -> Option<f32> {
        let distance = coordinate - self.start;
        if distance >= 0. && distance < self.size {
            return Some(distance);
        }
        let within = distance.rem_euclid(self.step?);
        (within < self.size).then_some(within)
    }
    fn visible(self, low: f32, high: f32) -> (f32, usize) {
        let Some(step) = self.step else {
            return (
                self.start,
                usize::from(self.start < high && self.start + self.size > low),
            );
        };
        let mut first = low - (low - self.start).rem_euclid(step);
        if first + self.size <= low {
            first += step;
        }
        (first, ((high - first) / step).ceil() as usize)
    }
    fn fractional(self) -> bool {
        self.size.fract() != 0.
            || self.start.fract() != 0.
            || self.step.is_some_and(|step| step.fract() != 0.)
    }
}

enum Source<'a> {
    Bitmap(&'a ImageResource),
    Gradient(&'a ferrum_css::gradient::Gradient),
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint(
    painter: &mut Painter,
    params: &PaintWebpageParams<'_>,
    bounds: Rect,
    radii: [f32; 4],
    edges: [EdgeSizes; 2],
    opacity: f32,
    style: &ComputedStyle,
    paint_color: bool,
) {
    paint_inner(
        painter,
        params,
        bounds,
        radii,
        edges,
        None,
        opacity,
        style,
        paint_color,
    );
}

/// Paints the root canvas background per CSS Backgrounds & Borders 3 §2.11.2:
/// images/gradients are sized and positioned against the root element's box
/// (`origin_bounds`, `origin_edges`), while the painting area extends across
/// `canvas_bounds`.
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_canvas(
    painter: &mut Painter,
    params: &PaintWebpageParams<'_>,
    origin_bounds: Rect,
    origin_edges: [EdgeSizes; 2],
    canvas_bounds: Rect,
    opacity: f32,
    style: &ComputedStyle,
) {
    paint_inner(
        painter,
        params,
        origin_bounds,
        [0.0; 4],
        origin_edges,
        Some(canvas_bounds),
        opacity,
        style,
        false,
    );
}

#[allow(clippy::too_many_arguments)]
fn paint_inner(
    painter: &mut Painter,
    params: &PaintWebpageParams<'_>,
    bounds: Rect,
    radii: [f32; 4],
    edges: [EdgeSizes; 2],
    canvas_clip: Option<Rect>,
    opacity: f32,
    style: &ComputedStyle,
    paint_color: bool,
) {
    let zoom = params.zoom;
    if style.background_clip_text || zoom <= 0. || opacity <= 0. {
        return;
    }
    let boxes = Boxes {
        bounds,
        radii,
        border: edges[0],
        padding: edges[1],
        zoom,
    };
    if paint_color && style.background_color.a > 0 {
        let clip = style
            .background_layers
            .last()
            .map_or(style.background_pattern.clip, |l| l.pattern.clip);
        let (b, radii) = boxes.area(clip);
        painter.fill_rounded_rect(
            b.x,
            b.y,
            b.width,
            b.height,
            radii,
            style.background_color.with_opacity(opacity).to_rgba_array(),
        );
    }
    let mut draw = |source: Source<'_>, size, px, py, pattern: BgPattern, fixed| {
        let (clip, radii) = match canvas_clip {
            Some(canvas) => (canvas, [0.0; 4]),
            None => boxes.area(pattern.clip),
        };
        if clip.width <= 0. || clip.height <= 0. {
            return;
        }
        let area = if fixed {
            params.viewport_rect
        } else {
            boxes.area(pattern.origin).0
        };
        let intrinsic = match source {
            Source::Bitmap(img) => Some((img.width as f32 * zoom, img.height as f32 * zoom)),
            Source::Gradient(_) => None,
        };
        let Some((w, h)) = tile_size(area, intrinsic, size, pattern.repeat, zoom) else {
            return;
        };
        let x = Axis::new(area.x, area.width, w, px, pattern.repeat[0], zoom);
        let y = Axis::new(area.y, area.height, h, py, pattern.repeat[1], zoom);
        if !x.start.is_finite() || !y.start.is_finite() {
            return;
        }
        let full_x = x.covers(clip.x, clip.width);
        let full_y = y.covers(clip.y, clip.height);
        match source {
            Source::Gradient(gradient) => {
                let fill = gradient.resolve(w / zoom, h / zoom);
                if let Some(color) = fill.solid()
                    && full_x
                    && full_y
                {
                    painter.fill_rounded_rect(
                        clip.x,
                        clip.y,
                        clip.width,
                        clip.height,
                        radii,
                        color.with_opacity(opacity).to_rgba_array(),
                    );
                } else {
                    painter.fill_shaded_rounded(
                        clip.x,
                        clip.y,
                        clip.width,
                        clip.height,
                        radii,
                        fill.varies_x() || !full_x,
                        fill.varies_y() || !full_y,
                        |dx, dy| {
                            let (Some(u), Some(v)) = (x.sample(clip.x + dx), y.sample(clip.y + dy))
                            else {
                                return [0; 4];
                            };
                            fill.sample(u / zoom, v / zoom)
                                .with_opacity(opacity)
                                .to_rgba_array()
                        },
                    );
                }
            }
            Source::Bitmap(res) => {
                let visible = painter.current_clip();
                let (tx, cols) = x.visible(
                    clip.x.max(visible.x0 as f32),
                    clip.right().min(visible.x1 as f32),
                );
                let (ty, rows) = y.visible(
                    clip.y.max(visible.y0 as f32),
                    clip.bottom().min(visible.y1 as f32),
                );
                if rows == 0 || cols == 0 {
                    return;
                }
                if res.width == 1 && res.height == 1 && full_x && full_y {
                    let img = res.for_display(w, h);
                    let mut color = img.get_pixel(0, 0);
                    color[3] = (color[3] as f32 * opacity).round() as u8;
                    painter.fill_rounded_rect(
                        clip.x,
                        clip.y,
                        clip.width,
                        clip.height,
                        radii,
                        color,
                    );
                } else if rows.saturating_mul(cols) > 4096
                    || w <= 0.5
                    || h <= 0.5
                    || (cols > 1 && x.fractional())
                    || (rows > 1 && y.fractional())
                {
                    let img = res.for_display(w, h);
                    // Sampling the visible area once avoids both fractional
                    // seams and unbounded work for sub-pixel tiles.
                    painter.fill_shaded_rounded(
                        clip.x,
                        clip.y,
                        clip.width,
                        clip.height,
                        radii,
                        img.width > 1 || !full_x,
                        img.height > 1 || !full_y,
                        |dx, dy| {
                            let (Some(u), Some(v)) = (x.sample(clip.x + dx), y.sample(clip.y + dy))
                            else {
                                return [0; 4];
                            };
                            let mut color = img.sample_bilinear(u / w, v / h);
                            color[3] = (color[3] as f32 * opacity).round() as u8;
                            color
                        },
                    );
                } else {
                    painter.push_rounded_clip(clip.x, clip.y, clip.width, clip.height, radii);
                    for row in 0..rows {
                        for col in 0..cols {
                            painter.draw_image_resource(
                                tx + col as f32 * x.step.unwrap_or(0.),
                                ty + row as f32 * y.step.unwrap_or(0.),
                                w,
                                h,
                                [0.; 4],
                                res,
                                opacity,
                            );
                        }
                    }
                    painter.pop_clip();
                }
            }
        }
    };
    if !style.background_layers.is_empty() {
        for layer in style.background_layers.iter().rev() {
            let source = match &layer.image {
                BackgroundLayerImage::Gradient(g) => Source::Gradient(g),
                BackgroundLayerImage::Url(u) => {
                    let Some(img) = params.images.get(u) else {
                        continue;
                    };
                    Source::Bitmap(img)
                }
                BackgroundLayerImage::None => continue,
            };
            draw(
                source,
                layer.size,
                layer.pos_x,
                layer.pos_y,
                layer.pattern,
                layer.fixed,
            );
        }
    } else {
        let mut single = |source| {
            draw(
                source,
                style.background_size,
                style.background_pos_x,
                style.background_pos_y,
                style.background_pattern,
                style.background_fixed,
            )
        };
        if let Some(layers) = &style.background_gradient {
            for gradient in layers.iter().rev() {
                single(Source::Gradient(gradient));
            }
        }
        if let Some(url) = &style.background_image_url
            && let Some(img) = params.images.get(url)
        {
            single(Source::Bitmap(img));
        }
    }
}
