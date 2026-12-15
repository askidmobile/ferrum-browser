//! Bounded offscreen layers. A surface covers only the visible source
//! rectangle of the CSS plane, including content moved into view from
//! outside the viewport. Apply filters before compositing into the parent.
use crate::{
    Rect,
    stacking::{Phase, PlacedView, Step, mapped},
};
use ferrum_css::effects::{Effect, Filters};
use ferrum_css::matrix::Affine;
use ferrum_render::{ClipRect, Painter, canvas::RoundedClip};
mod filter;
mod surface;

#[derive(Default)]
pub(crate) struct Layers {
    stack: Vec<Layer>,
    pixels: usize,
    work: usize,
}
struct Layer {
    end: usize,
    dest: ClipRect,
    parent: Painter,
    inverse: Affine,
    curves: Vec<RoundedClip>,
    vp: Rect,
    opacity: f32,
    absolute_opacity: f32,
    effects: Option<Filters>,
}

fn rect(r: Rect, z: f32, vp: Rect, extra: f32) -> ClipRect {
    ClipRect {
        x0: (vp.x + (r.x - extra) * z).floor() as i32,
        y0: (vp.y + (r.y - extra) * z).floor() as i32,
        x1: (vp.x + (r.right() + extra) * z).ceil() as i32,
        y1: (vp.y + (r.bottom() + extra) * z).ceil() as i32,
    }
}
fn include(area: &mut ClipRect, r: ClipRect) {
    if r.is_empty() {
        return;
    }
    area.x0 = area.x0.min(r.x0);
    area.y0 = area.y0.min(r.y0);
    area.x1 = area.x1.max(r.x1);
    area.y1 = area.y1.max(r.y1);
}
fn spread(effects: &[Effect]) -> f32 {
    effects
        .iter()
        .map(|f| match *f {
            Effect::Shadow { x, y, sigma, .. } => x.abs().max(y.abs()) + 3. * sigma + 2.,
            Effect::Blur(sigma) => 3. * sigma + 2.,
            _ => 0.,
        })
        .sum()
}

fn extent(plan: &[Step], placed: &PlacedView<'_>, vp: Rect, z: f32) -> ClipRect {
    let mut out = ClipRect {
        x0: i32::MAX,
        y0: i32::MAX,
        x1: i32::MIN,
        y1: i32::MIN,
    };
    let root = placed.get(plan[0].index);
    let plane = root.world.inverse().unwrap_or(Affine::EMPTY);
    let mut expansion = 0f32;
    for step in plan {
        let p = placed.get(step.index);
        if p.opacity <= 0.002 {
            continue;
        }
        let node = p.node;
        let relative = if p.world == root.world {
            Affine::IDENTITY
        } else {
            plane * p.world
        };
        let clip = rect(mapped(p.source_clip(), relative), z, vp, 0.);
        let scale = (relative.a.abs() + relative.c.abs()).max(relative.b.abs() + relative.d.abs());
        if clip.is_empty() {
            continue;
        }
        if step.phase == Phase::Box {
            let bounds = p.client_rect(node.dims.border_box());
            let pad = node
                .style
                .box_shadows
                .iter()
                .filter(|s| !s.inset)
                .map(|s| s.offset_x.abs().max(s.offset_y.abs()) + s.spread.max(0.) + s.blur * 1.6)
                .fold(2., f32::max);
            include(
                &mut out,
                rect(mapped(bounds, relative), z, vp, scale * (pad + 1.)).intersect(clip),
            );
            if let Some(effects) = &node.style.filters {
                expansion += spread(effects) * scale
            }
        } else if step.phase == Phase::Text {
            for run in &node.text_runs {
                let mut r = p.client_rect(run.rect);
                r.y -= p.local_y;
                include(
                    &mut out,
                    rect(
                        mapped(r, relative),
                        z,
                        vp,
                        scale * node.style.font_size.max(2.),
                    )
                    .intersect(clip),
                );
            }
        }
    }
    if !out.is_empty() {
        let pad = (expansion * z).ceil() as i32;
        out.x0 = out.x0.saturating_sub(pad);
        out.x1 = out.x1.saturating_add(pad);
        out.y0 = out.y0.saturating_sub(pad);
        out.y1 = out.y1.saturating_add(pad);
    }
    out.intersect(rect(root.source_clip(), z, vp, 0.))
}

impl Layers {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }

    pub fn viewport(&self, root: Rect) -> Rect {
        self.stack.last().map_or(root, |layer| layer.vp)
    }

    /// None culls a whole stacking context. Paint and input both exclude
    /// degenerate transforms. Never draw untransformed content when a
    /// transformed layer cannot be allocated.
    #[allow(clippy::too_many_arguments)]
    pub fn begin(
        &mut self,
        painter: &mut Painter,
        placed: &PlacedView<'_>,
        plan: &[Step],
        index: usize,
        vp: Rect,
        z: f32,
        direct: bool,
    ) -> Option<f32> {
        let step = plan[index];
        let p = placed.get(step.index);
        let inherited = self.stack.last().map_or(1., |g| g.absolute_opacity);
        let alpha = (p.opacity / inherited).clamp(0., 1.);
        let effects = &p.node.style.filters;
        let end = step.group_end as usize;
        if end <= index {
            return Some(alpha);
        }
        let transformed = p.local != Affine::IDENTITY;
        if direct || (!transformed && effects.is_none() && alpha >= 1.) {
            return Some(alpha);
        }
        if p.opacity <= 0.002 || p.clip.width <= 0. || p.clip.height <= 0. {
            return None;
        }
        let fallback = (!transformed).then_some(alpha);
        if self.stack.len() >= 24 {
            return fallback;
        }
        let transform = p.local.in_space(vp.x, vp.y, z);
        let mut inverse = transform.inverse()?;
        let clip = rect(p.clip, z, vp, 0.).intersect(painter.current_clip());
        if clip.is_empty() {
            return None;
        }
        let area = extent(&plan[index..end], placed, vp, z);
        if area.is_empty() {
            return None;
        }
        let width = (area.x1 as i64 - area.x0 as i64) as usize;
        let height = (area.y1 as i64 - area.y0 as i64) as usize;
        let pixels = width.saturating_mul(height);
        if pixels > 16 << 20 || self.pixels + pixels > 16 << 20 {
            return fallback;
        }
        let dest = if transformed {
            let bounds = mapped(
                Rect {
                    x: area.x0 as f32,
                    y: area.y0 as f32,
                    width: width as f32,
                    height: height as f32,
                },
                transform,
            );
            rect(bounds, 1., Rect::default(), 0.)
        } else {
            area
        }
        .intersect(clip);
        if dest.is_empty() {
            return None;
        }
        let samples = (dest.x1 - dest.x0) as usize * (dest.y1 - dest.y0) as usize;
        let cost = pixels
            .saturating_mul(
                1 + effects
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .map(|e| match e {
                        Effect::Blur(_) | Effect::Shadow { .. } => 8,
                        _ => 1,
                    })
                    .sum::<usize>(),
            )
            .saturating_add(samples.saturating_mul(if transformed { 4 } else { 1 }));
        if self.work.saturating_add(cost) > 160 << 20 {
            return fallback;
        }
        let Some(surface) = Painter::transparent(width as u32, height as u32) else {
            return fallback;
        };
        let mut curves = Vec::new();
        if transformed {
            let mut ancestor = p.curved_parent;
            while let Some(index) = ancestor {
                let parent = placed.get(index);
                let (r, radii) = parent.overflow_curve();
                curves.push(RoundedClip::new(
                    vp.x + r.x * z,
                    vp.y + r.y * z,
                    r.width * z,
                    r.height * z,
                    radii.map(|v| v * z),
                ));
                ancestor = parent.curved_parent;
            }
        }
        inverse.e -= area.x0 as f32;
        inverse.f -= area.y0 as f32;
        self.pixels += pixels;
        self.work += cost;
        self.stack.push(Layer {
            end,
            dest,
            inverse,
            curves,
            parent: std::mem::replace(painter, surface),
            vp: Rect {
                x: vp.x - area.x0 as f32,
                y: vp.y - area.y0 as f32,
                ..vp
            },
            opacity: alpha,
            absolute_opacity: p.opacity,
            effects: effects.clone(),
        });
        Some(1.)
    }

    pub fn finish(&mut self, painter: &mut Painter, end: usize, z: f32) {
        while self.stack.last().is_some_and(|g| g.end == end) {
            let group = self.stack.pop().unwrap();
            let mut src = std::mem::replace(painter, group.parent);
            self.pixels -= src.pixels.len();
            let width = src.width as usize;
            if let Some(filters) = group.effects {
                filter::apply(&mut src.pixels, width, width, &filters, z);
            }
            surface::composite(
                painter,
                &src,
                group.dest,
                group.inverse,
                (group.opacity * 255.).round() as u32,
                &group.curves,
            );
        }
    }
}
#[inline]
fn scale(pixel: u32, alpha: u32) -> u32 {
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
fn over(fg: u32, bg: u32) -> u32 {
    let a = fg >> 24;
    if a == 0 {
        return bg;
    }
    if a == 255 {
        return fg;
    }
    // Every premultiplied channel is bounded by alpha, so sums cannot
    // carry into an adjacent byte.
    fg + scale(bg, 255 - a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LayoutContext, PaintWebpageParams, build_layout_tree, paint_webpage};
    use ferrum_css::{InteractionState, MediaViewport, compute_styles};
    use ferrum_html::parse_html;
    use ferrum_render::FontSystem;
    use std::collections::HashMap;

    fn render(page: &str) -> Painter {
        let doc = parse_html(page);
        let styles = compute_styles(
            &doc,
            &[],
            MediaViewport {
                width: 160.,
                height: 120.,
                ..Default::default()
            },
            &InteractionState::default(),
        );
        let mut fonts = FontSystem::new();
        let images = HashMap::new();
        let layout = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 160.,
            viewport_h: 120.,
        });
        let mut painter = Painter::new(184, 153);
        painter.clear([9, 8, 7, 255]);
        paint_webpage(
            &mut painter,
            &mut fonts,
            PaintWebpageParams {
                doc: &doc,
                styles: &styles,
                layout: &layout,
                images: &images,
                svg_cache: &mut HashMap::new(),
                viewport_rect: Rect {
                    x: 9.,
                    y: 12.,
                    width: 160.,
                    height: 120.,
                },
                zoom: 1.,
                scroll_x: 0.,
                scroll_y: 0.,
                frame_surfaces: None,
                focused_node: None,
                caret_visible: false,
                search_matches: &[],
                active_match_idx: None,
                selection_rects: &[],
                inspected_node: None,
                elem_scroll_y: None,
            },
        );
        assert_eq!(painter.pixels[0], 0xff090807);
        assert_eq!(*painter.pixels.last().unwrap(), 0xff090807);
        painter
    }
    fn pixel(p: &Painter, x: usize, y: usize) -> u32 {
        p.pixels[(y + 12) * p.width as usize + x + 9]
    }
    #[test]
    fn opacity_is_applied_once_to_overlapping_children() {
        let p = render(
            r#"<body style="margin:0;background:white"><div style="opacity:50%;position:relative;width:100px;height:60px;background:lime">
        <div style="position:absolute;left:10px;top:0;width:60px;height:40px;background:blue"></div>
        <div style="position:absolute;left:40px;top:0;width:60px;height:40px;background:red"></div></div></body>"#,
        );
        assert_eq!(pixel(&p, 28, 20), 0xff7f7fff);
        assert_eq!(pixel(&p, 55, 20), 0xffff7f7f);
        assert_eq!(pixel(&p, 55, 20), pixel(&p, 82, 20));
        assert_eq!(pixel(&p, 82, 54), 0xff7fff7f);
        assert_eq!(pixel(&p, 111, 54), 0xffffffff);
    }
    #[test]
    fn nested_filter_opacity_and_bounds_are_isolated() {
        let p = render(
            r#"<body style="margin:0;background:white">
        <div style="filter:saturate(50%);opacity:.5;width:90px;height:60px;background:red">
            <div style="width:50px;height:60px;filter:invert(100%);background:cyan"></div>
        </div>
        <div style="background:blue;width:50px;height:50px;filter:grayscale()"></div></body>"#,
        );
        assert_eq!(pixel(&p, 22, 22), pixel(&p, 69, 22));
        let [b, g, r, a] = pixel(&p, 22, 22).to_le_bytes();
        assert_eq!((b, g, r, a), (141, 141, 205, 255));
        assert_eq!(pixel(&p, 22, 80), 0xff121212);
        assert_eq!(pixel(&p, 69, 80), 0xffffffff);
    }

    #[test]
    fn blur_and_drop_shadow_clamp_to_the_active_layer() {
        let p = render(
            r#"<body style="margin:0;background:white">
        <div style="margin-left:30px;width:30px;height:50px;background:red;filter:drop-shadow(40px 0 0 blue)"></div>
        <div style="margin-left:30px;width:30px;height:50px;background:blue;filter:blur(2px)"></div>
        </body>"#,
        );
        assert_eq!(pixel(&p, 32, 22), 0xffff0000);
        assert_eq!(pixel(&p, 77, 22), 0xff0000ff);
        assert_eq!(pixel(&p, 67, 22), 0xffffffff);
        assert_eq!(pixel(&p, 45, 75), 0xff0000ff);
        assert!(matches!(pixel(&p,29,75).to_le_bytes(),[255,g,r,255] if g==r&&g>100&&g<255));
        assert_eq!(pixel(&p, 20, 75), 0xffffffff);
    }
    #[test]
    fn transformed_planes_include_offscreen_sources_and_discard_singular_groups() {
        let p = render(
            r#"<body style="margin:0;background:white">
          <div style="position:absolute;top:20px;left:60px;width:40px;height:15px;transform-origin:0 0;transform:rotate(90deg);background:red"></div>
          <div style="position:absolute;top:20px;left:100px;width:20px;height:20px;background:blue;transform:scaleX(0)"></div>
          <div style="position:absolute;top:80px;left:-60px;width:20px;height:20px;background:lime;transform-origin:60px 0;transform:scaleX(-1)"></div>
        </body>"#,
        );
        assert_eq!(pixel(&p, 50, 40), 0xffff0000);
        assert_eq!(pixel(&p, 80, 25), 0xffffffff);
        assert_eq!(pixel(&p, 110, 25), 0xffffffff);
        assert_eq!(pixel(&p, 50, 90), 0xff00ff00);
        assert_eq!(pixel(&p, 70, 90), 0xffffffff);
    }
    #[test]
    fn rounded_clip_applies_after_nested_scale_and_rotation() {
        let p = render(
            r#"<body style="margin:0;background:white">
          <div style="position:absolute;left:20px;top:10px;overflow:hidden;width:64px;height:64px;border-radius:24px">
            <div style="height:32px;width:40px;transform-origin:0 0;scale:2;background:blue">
              <div style="position:absolute;top:10px;left:24px;background:red;width:12px;height:8px;transform-origin:0 0;rotate:90deg"></div>
            </div>
          </div></body>"#,
        );
        assert_eq!(pixel(&p, 21, 11), 0xffffffff);
        assert_eq!(pixel(&p, 27, 39), 0xff0000ff);
        assert_eq!(pixel(&p, 60, 38), 0xffff0000);
        assert_eq!(pixel(&p, 77, 38), 0xff0000ff);
        assert_eq!(pixel(&p, 91, 38), 0xffffffff);
    }
    #[test]
    fn packed_alpha_scaling_matches_each_channel() {
        for alpha in 0..=255 {
            for v in 0..=255u8 {
                let value = [v, !v, v.rotate_left(2), v.wrapping_mul(13)];
                let want = value.map(|c| ((c as u32 * alpha + 127) / 255) as u8);
                assert_eq!(scale(u32::from_le_bytes(value), alpha).to_le_bytes(), want);
            }
        }
    }
}
