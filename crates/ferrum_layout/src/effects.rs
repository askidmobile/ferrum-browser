//! Bounded offscreen layers. A surface covers only the visible source
//! rectangle of the CSS plane, including content moved into view from
//! outside the viewport. Apply filters before compositing into the parent.
use crate::{
    Rect,
    stacking::{Phase, PlacedView, Step, mapped},
};
use ferrum_css::effects::{Effect, Filters};
use ferrum_css::matrix::Affine;
use ferrum_render::{
    ClipRect, Painter,
    canvas::{ClipShape, RoundedClip},
};
pub(crate) mod backdrop;
mod filter;
mod surface;

#[derive(Default)]
pub(crate) struct Layers {
    stack: Vec<Layer>,
    pixels: usize,
    work: usize,
}
struct DeferredBackdrop {
    sx: f32,
    sy: f32,
    sw: f32,
    sh: f32,
    radii: [f32; 4],
    filters: Filters,
    dest_clip: ClipRect,
    area: ClipRect,
    /// Local-space sampling transform and border box for transformed layers.
    local: Option<(Affine, f32, f32, f32, f32)>,
}
struct Layer {
    end: usize,
    owner: usize,
    backdrop_applied: bool,
    deferred_backdrop: Option<DeferredBackdrop>,
    dest: ClipRect,
    parent: Painter,
    inverse: Affine,
    curves: Vec<ClipShape>,
    deferred_shape_owner: Option<usize>,
    self_clip_shape: Option<ClipShape>,
    vp: Rect,
    opacity: f32,
    absolute_opacity: f32,
    effects: Option<Filters>,
    mask: Option<(Rect, std::sync::Arc<[ferrum_css::gradient::Gradient]>)>,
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
            let mut pad = node
                .style
                .box_shadows
                .iter()
                .filter(|s| !s.inset)
                .map(|s| s.offset_x.abs().max(s.offset_y.abs()) + s.spread.max(0.) + s.blur * 1.6)
                .fold(2., f32::max);
            if node.style.outline_visible && node.style.outline_width > 0. {
                pad = pad.max(node.style.outline_width + node.style.outline_offset.max(0.));
            }
            include(
                &mut out,
                rect(mapped(bounds, relative), z, vp, scale * (pad + 1.)).intersect(clip),
            );
            if let Some(mr) = node.list_marker_rect() {
                include(
                    &mut out,
                    rect(mapped(p.client_rect(mr), relative), z, vp, scale * 2.).intersect(clip),
                );
            }
            if let Some(effects) = &node.style.filters {
                expansion += spread(effects) * scale
            }
        } else if step.phase == Phase::Outline {
            if node.style.outline_visible && node.style.outline_width > 0. {
                let bounds = p.client_rect(node.dims.border_box());
                let pad = node.style.outline_width + node.style.outline_offset.max(0.);
                include(
                    &mut out,
                    rect(mapped(bounds, relative), z, vp, scale * (pad + 1.)).intersect(clip),
                );
            }
        } else if step.phase == Phase::Text {
            for run in &node.text_runs {
                let mut r = p.client_rect(run.rect);
                r.x -= p.local_x;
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

    #[inline]
    pub fn is_deferred_shape(&self, node_index: usize) -> bool {
        self.stack
            .iter()
            .any(|l| l.deferred_shape_owner == Some(node_index))
    }

    /// True when the top layer belongs to `node_index` and already composited
    /// its `backdrop-filter` onto the parent surface in `begin`.
    #[inline]
    pub fn backdrop_applied_for(&self, node_index: usize) -> bool {
        self.stack
            .last()
            .is_some_and(|l| l.owner == node_index && l.backdrop_applied)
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
        let mask = &p.node.style.mask_gradients;
        let end = step.group_end as usize;
        if end <= index {
            return Some(alpha);
        }
        let transformed = p.local != Affine::IDENTITY;
        if direct || (!transformed && effects.is_none() && mask.is_none() && alpha >= 1.) {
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
                1 + mask.as_ref().map_or(0, |layers| layers.len()) + effects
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
        let Some(mut surface) = Painter::transparent(width as u32, height as u32) else {
            return fallback;
        };
        let mut curves = Vec::new();
        if transformed {
            let mut ancestor = p.curved_parent;
            while let Some(index) = ancestor {
                let parent = placed.get(index);
                let (r, radii) = parent.overflow_curve();
                curves.push(ClipShape::Rounded(RoundedClip::new(
                    vp.x + r.x * z,
                    vp.y + r.y * z,
                    r.width * z,
                    r.height * z,
                    radii.map(|v| v * z),
                )));
                ancestor = parent.curved_parent;
            }
        }
        if transformed || p.shape_parent.is_some() {
            let mut shape_anc = p.shape_parent;
            while let Some(idx) = shape_anc {
                let parent = placed.get(idx);
                if !self.is_deferred_shape(idx)
                    && let Some((_, shape)) = parent.clip_path_shape()
                {
                    curves.push(shape.mapped(vp.x, vp.y, z));
                }
                shape_anc = parent.shape_parent;
            }
        }
        let layer_vp = Rect {
            x: vp.x - area.x0 as f32,
            y: vp.y - area.y0 as f32,
            ..vp
        };
        let (deferred_shape_owner, self_clip_shape) = if effects.is_some()
            && let Some((_, shape)) = p.clip_path_shape()
        {
            (Some(step.index), Some(shape.mapped(layer_vp.x, layer_vp.y, z)))
        } else {
            (None, None)
        };
        inverse.e -= area.x0 as f32;
        inverse.f -= area.y0 as f32;
        // A layer that becomes a backdrop root has no painted pixels of its
        // own. Apply the element's backdrop-filter to the parent surface
        // before its content is composited over it.
        let mut backdrop_applied = false;
        let mut deferred_backdrop = None;
        if !p.node.style.visibility_hidden
            && let Some(filters) = &p.node.style.backdrop_filters
        {
            let bb = p.node.dims.border_box();
            let rel = Rect {
                x: bb.x - p.x_scroll,
                y: bb.y - p.y_scroll,
                width: bb.width,
                height: bb.height,
            };
            let placed = mapped(rel, p.local);
            let sx = vp.x + placed.x * z;
            let sy = vp.y + placed.y * z;
            let sw = placed.width * z;
            let sh = placed.height * z;
            let radii = p
                .node
                .style
                .resolved_border_radius(bb.width, bb.height)
                .map(|r| r * z);
            let clip = rect(p.clip, z, vp, 0.).intersect(painter.current_clip());
            if !clip.is_empty() {
                if transformed {
                    let forward = Affine {
                        a: transform.a,
                        b: transform.b,
                        c: transform.c,
                        d: transform.d,
                        e: transform.a * area.x0 as f32
                            + transform.c * area.y0 as f32
                            + transform.e,
                        f: transform.b * area.x0 as f32
                            + transform.d * area.y0 as f32
                            + transform.f,
                    };
                    let lx = layer_vp.x + rel.x * z;
                    let ly = layer_vp.y + rel.y * z;
                    let lw = rel.width * z;
                    let lh = rel.height * z;
                    if effects.is_none() {
                        if painter.is_recording() {
                            deferred_backdrop = Some(DeferredBackdrop {
                                sx,
                                sy,
                                sw,
                                sh,
                                radii,
                                filters: std::sync::Arc::clone(filters),
                                dest_clip: clip,
                                area,
                                local: Some((forward, lx, ly, lw, lh)),
                            });
                        } else {
                            painter.push_clip(
                                clip.x0 as f32,
                                clip.y0 as f32,
                                (clip.x1 - clip.x0) as f32,
                                (clip.y1 - clip.y0) as f32,
                            );
                            backdrop::apply_transformed(
                                painter,
                                &mut surface,
                                (0, 0),
                                forward,
                                lx,
                                ly,
                                lw,
                                lh,
                                radii,
                                filters,
                                z,
                            );
                            painter.pop_clip();
                        }
                    } else {
                        let tx0 = lx.floor() as i32;
                        let ty0 = ly.floor() as i32;
                        let tx1 = (lx + lw).ceil() as i32;
                        let ty1 = (ly + lh).ceil() as i32;
                        let tw = (tx1 - tx0).max(0) as u32;
                        let th = (ty1 - ty0).max(0) as u32;
                        let mut bg_inv = inverse;
                        bg_inv.e -= tx0 as f32;
                        bg_inv.f -= ty0 as f32;
                        if tw > 0
                            && th > 0
                            && (tw as usize).saturating_mul(th as usize) <= (16 << 20)
                        {
                            if painter.is_recording() {
                                let filters = std::sync::Arc::clone(filters);
                                let bg_curves = curves.clone();
                                let halo = backdrop::transformed_pad_px(&filters, z, forward);
                                painter.record_custom_with_halo(
                                    dest.y0,
                                    dest.y1,
                                    halo,
                                    move |band, band_y0, band_y1| {
                                        let sub = ClipRect {
                                            x0: dest.x0,
                                            x1: dest.x1,
                                            y0: dest.y0.max(band_y0),
                                            y1: dest.y1.min(band_y1),
                                        };
                                        if sub.is_empty() {
                                            return;
                                        }
                                        let Some(mut bg) = Painter::transparent(tw, th) else {
                                            return;
                                        };
                                        let c = clip.intersect(band.current_clip());
                                        if c.is_empty() {
                                            return;
                                        }
                                        band.push_clip(
                                            c.x0 as f32,
                                            c.y0 as f32,
                                            (c.x1 - c.x0) as f32,
                                            (c.y1 - c.y0) as f32,
                                        );
                                        backdrop::apply_transformed(
                                            band,
                                            &mut bg,
                                            (-tx0, -ty0),
                                            forward,
                                            lx,
                                            ly,
                                            lw,
                                            lh,
                                            radii,
                                            &filters,
                                            z,
                                        );
                                        surface::composite(band, &bg, sub, bg_inv, 255, &bg_curves);
                                        band.pop_clip();
                                    },
                                );
                            } else if let Some(mut bg) = Painter::transparent(tw, th) {
                                painter.push_clip(
                                    clip.x0 as f32,
                                    clip.y0 as f32,
                                    (clip.x1 - clip.x0) as f32,
                                    (clip.y1 - clip.y0) as f32,
                                );
                                backdrop::apply_transformed(
                                    painter,
                                    &mut bg,
                                    (-tx0, -ty0),
                                    forward,
                                    lx,
                                    ly,
                                    lw,
                                    lh,
                                    radii,
                                    filters,
                                    z,
                                );
                                surface::composite(painter, &bg, dest, bg_inv, 255, &curves);
                                painter.pop_clip();
                            }
                        }
                    }
                } else if effects.is_none() {
                    if painter.is_recording() {
                        deferred_backdrop = Some(DeferredBackdrop {
                            sx,
                            sy,
                            sw,
                            sh,
                            radii,
                            filters: std::sync::Arc::clone(filters),
                            dest_clip: clip,
                            area,
                            local: None,
                        });
                    } else {
                        painter.push_clip(
                            clip.x0 as f32,
                            clip.y0 as f32,
                            (clip.x1 - clip.x0) as f32,
                            (clip.y1 - clip.y0) as f32,
                        );
                        backdrop::apply_region(
                            painter,
                            &mut surface,
                            (-area.x0, -area.y0),
                            sx,
                            sy,
                            sw,
                            sh,
                            radii,
                            filters,
                            z,
                        );
                        painter.pop_clip();
                    }
                } else {
                    painter.push_clip(
                        clip.x0 as f32,
                        clip.y0 as f32,
                        (clip.x1 - clip.x0) as f32,
                        (clip.y1 - clip.y0) as f32,
                    );
                    backdrop::apply(painter, sx, sy, sw, sh, radii, filters, z);
                    painter.pop_clip();
                }
            }
            backdrop_applied = true;
        }
        self.pixels += pixels;
        self.work += cost;
        self.stack.push(Layer {
            end,
            owner: step.index,
            backdrop_applied,
            deferred_backdrop,
            dest,
            inverse,
            curves,
            deferred_shape_owner,
            self_clip_shape,
            parent: std::mem::replace(painter, surface),
            vp: layer_vp,
            opacity: alpha,
            absolute_opacity: p.opacity,
            effects: effects.clone(),
            mask: mask.as_ref().map(|layers| {
                (p.client_rect(p.node.dims.border_box()), layers.clone())
            }),
        });
        Some(1.)
    }

    /// Closes every layer whose stacking group has ended at or before `end`.
    /// Band-culled plan steps may skip a group's exclusive end position, so
    /// the next painted step (or the final `finish` at plan length) must
    /// composite all finished layers instead of waiting for an exact match.
    pub fn finish(&mut self, painter: &mut Painter, end: usize, z: f32) {
        while self.stack.last().is_some_and(|g| g.end <= end) {
            let group = self.stack.pop().unwrap();
            let mut src = std::mem::replace(painter, group.parent);
            self.pixels -= src.pixels.len();
            let width = src.width as usize;
            if let Some(filters) = group.effects {
                filter::apply(&mut src.pixels, width, width, &filters, z);
            }
            if let Some(shape) = group.self_clip_shape {
                apply_clip_shape(&mut src, &shape);
            }
            if let Some((bounds, gradients)) = group.mask {
                apply_gradient_mask(&mut src, bounds, group.vp, z, &gradients);
            }
            let alpha_u32 = (group.opacity * 255.).round() as u32;
            if painter.is_recording() {
                let dest_rect = group.dest;
                let inverse = group.inverse;
                let curves = group.curves;
                if let Some(db) = group.deferred_backdrop {
                    let pad = if let Some((fwd, _, _, _, _)) = db.local {
                        backdrop::transformed_pad_px(&db.filters, z, fwd)
                    } else {
                        backdrop::pad_px(&db.filters, z)
                    };
                    painter.record_custom_with_halo(
                        dest_rect.y0,
                        dest_rect.y1,
                        pad,
                        move |band, band_y0, band_y1| {
                            let sub = ClipRect {
                                x0: dest_rect.x0,
                                x1: dest_rect.x1,
                                y0: dest_rect.y0.max(band_y0),
                                y1: dest_rect.y1.min(band_y1),
                            };
                            if sub.is_empty() {
                                return;
                            }
                            if let Some((forward, lx, ly, lw, lh)) = db.local {
                                let Some(mut scratch) =
                                    Painter::transparent(src.width, src.height)
                                else {
                                    surface::composite(
                                        band, &src, sub, inverse, alpha_u32, &curves,
                                    );
                                    return;
                                };
                                let c = db.dest_clip.intersect(band.current_clip());
                                if !c.is_empty() {
                                    band.push_clip(
                                        c.x0 as f32,
                                        c.y0 as f32,
                                        (c.x1 - c.x0) as f32,
                                        (c.y1 - c.y0) as f32,
                                    );
                                    backdrop::apply_transformed(
                                        band,
                                        &mut scratch,
                                        (0, 0),
                                        forward,
                                        lx,
                                        ly,
                                        lw,
                                        lh,
                                        db.radii,
                                        &db.filters,
                                        z,
                                    );
                                    band.pop_clip();
                                }
                                for (dst, &fg) in scratch.pixels.iter_mut().zip(&src.pixels) {
                                    if fg != 0 {
                                        *dst = over(fg, *dst);
                                    }
                                }
                                surface::composite(
                                    band, &scratch, sub, inverse, alpha_u32, &curves,
                                );
                                return;
                            }
                            let bw = (sub.x1 - sub.x0) as u32;
                            let bh = (sub.y1 - sub.y0) as u32;
                            let Some(mut scratch) = Painter::transparent(bw, bh) else {
                                surface::composite(band, &src, sub, inverse, alpha_u32, &curves);
                                return;
                            };
                            let c = db.dest_clip.intersect(band.current_clip());
                            if !c.is_empty() {
                                band.push_clip(
                                    c.x0 as f32,
                                    c.y0 as f32,
                                    (c.x1 - c.x0) as f32,
                                    (c.y1 - c.y0) as f32,
                                );
                                backdrop::apply_region(
                                    band,
                                    &mut scratch,
                                    (-sub.x0, -sub.y0),
                                    db.sx,
                                    db.sy,
                                    db.sw,
                                    db.sh,
                                    db.radii,
                                    &db.filters,
                                    z,
                                );
                                band.pop_clip();
                            }
                            let scratch_inv = Affine {
                                e: -sub.x0 as f32,
                                f: -sub.y0 as f32,
                                ..Affine::IDENTITY
                            };
                            for py in sub.y0..sub.y1 {
                                let sy = py - db.area.y0;
                                if sy < 0 || sy >= src.height as i32 {
                                    continue;
                                }
                                let dy = (py - sub.y0) as usize * bw as usize;
                                let srow = sy as usize * src.width as usize;
                                for px in sub.x0..sub.x1 {
                                    let sx = px - db.area.x0;
                                    if sx < 0 || sx >= src.width as i32 {
                                        continue;
                                    }
                                    let fg = src.pixels[srow + sx as usize];
                                    if fg == 0 {
                                        continue;
                                    }
                                    let idx = dy + (px - sub.x0) as usize;
                                    scratch.pixels[idx] = over(fg, scratch.pixels[idx]);
                                }
                            }
                            surface::composite(band, &scratch, sub, scratch_inv, alpha_u32, &curves);
                        },
                    );
                } else {
                    painter.record_custom(dest_rect.y0, dest_rect.y1, move |band, band_y0, band_y1| {
                        let sub = ClipRect {
                            x0: dest_rect.x0,
                            x1: dest_rect.x1,
                            y0: dest_rect.y0.max(band_y0),
                            y1: dest_rect.y1.min(band_y1),
                        };
                        if !sub.is_empty() {
                            surface::composite(band, &src, sub, inverse, alpha_u32, &curves);
                        }
                    });
                }
            } else {
                surface::composite(
                    painter,
                    &src,
                    group.dest,
                    group.inverse,
                    alpha_u32,
                    &group.curves,
                );
            }
        }
    }
}

fn apply_clip_shape(src: &mut Painter, shape: &ClipShape) {
    let w = src.width as usize;
    if w == 0 {
        return;
    }
    for (row, pixels) in src.pixels.chunks_exact_mut(w).enumerate() {
        let y = row as f32 + 0.5;
        if shape.full_row(0.5, w as f32 - 0.5, y) {
            continue;
        }
        for (col, pixel) in pixels.iter_mut().enumerate() {
            if *pixel == 0 {
                continue;
            }
            let cov = shape.coverage(col as f32 + 0.5, y);
            if cov <= 0.0 {
                *pixel = 0;
            } else if cov < 1.0 {
                *pixel = scale(*pixel, (cov * 255.0).round() as u32);
            }
        }
    }
}

// CSS Masking: the default gradient mask uses border-box coordinates and
// additive alpha compositing. Apply it once to the filtered group, including
// descendants. The visible offscreen surface may only cover part of the box.
fn apply_gradient_mask(
    src: &mut Painter,
    bounds: Rect,
    vp: Rect,
    zoom: f32,
    gradients: &[ferrum_css::gradient::Gradient],
) {
    if bounds.width <= 0. || bounds.height <= 0. || zoom <= 0. {
        src.pixels.fill(0);
        return;
    }
    let origin_x = vp.x + bounds.x * zoom;
    let origin_y = vp.y + bounds.y * zoom;
    let layers: Vec<_> = gradients.iter()
        .map(|gradient| gradient.resolve(bounds.width, bounds.height))
        .collect();
    for (row, pixels) in src.pixels.chunks_exact_mut(src.width as usize).enumerate() {
        let y = (row as f32 + 0.5 - origin_y) / zoom;
        if y < 0. || y >= bounds.height {
            pixels.fill(0);
            continue;
        }
        for (col, pixel) in pixels.iter_mut().enumerate() {
            if *pixel == 0 {
                continue;
            }
            let x = (col as f32 + 0.5 - origin_x) / zoom;
            if x < 0. || x >= bounds.width {
                *pixel = 0;
                continue;
            }
            let mut alpha = 0u32;
            for layer in &layers {
                let a = layer.sample(x, y).a as u32;
                alpha += ((255 - alpha) * a + 127) / 255;
                if alpha == 255 {
                    break;
                }
            }
            *pixel = scale(*pixel, alpha);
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
                animation_time_ms: 0.0,
                scroll_x: 0.,
                scroll_y: 0.,
                frame_surfaces: None,
                focused_node: None,
                caret_visible: false,
                caret_rect: None,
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
    fn gradient_masks_combine_alpha_over_descendants_at_the_box_origin() {
        let p = render(r#"<body style="margin:0;background:white">
            <div style="margin-left:17px;width:90px;height:60px;
                mask-image:linear-gradient(to top,transparent 0%,transparent 20px,black 20px,black 100%),
                           linear-gradient(to right,black 0%,black 12px,transparent 24px,transparent 100%)">
                <div style="background:blue;width:100%;height:60px"></div>
            </div></body>"#);
        assert_eq!(pixel(&p, 16, 8), 0xffffffff);
        assert_eq!(pixel(&p, 95, 39), 0xff0000ff);
        assert_eq!(pixel(&p, 95, 40), 0xffffffff);
        assert_eq!(pixel(&p, 20, 47), 0xff0000ff);
        let [b, g, r, a] = pixel(&p, 35, 47).to_le_bytes();
        assert_eq!((a, b, g), (255, 255, r));
        assert!((125..=150).contains(&r), "faded channel {r}");
    }

    #[test]
    fn prefixed_mask_composes_after_a_filter_and_before_group_opacity() {
        let p = render(r#"<body style="margin:0;background:white">
            <div style="background:blue;width:80px;height:40px;filter:invert(100%);opacity:0.5;
              -webkit-mask-image:linear-gradient(to right,black 40px,transparent 40px)"></div>
            </body>"#);
        assert_eq!(pixel(&p, 12, 20), 0xffffff7f);
        assert_eq!(pixel(&p, 61, 20), 0xffffffff);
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
