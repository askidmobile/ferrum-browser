//! Continue only a root wheel gesture whose default action has already
//! been accepted. Never hit-test or dispatch an event on this thread.
use super::*;

pub(super) struct Scroll {
    pub painter: Painter,
    animator: SmoothWheelAnimator,
    region: (usize, usize, usize, usize),
    start: f32,
    target: f32,
    travel: i32,
    shifted: i32,
    sample_time: Instant,
    edge: Vec<u32>,
    commands: Option<ferrum_render::PaintDisplayList>,
    video: bool,
}

pub(super) struct Progress {
    pub y: f32,
    pub(super) target: f32,
    pub(super) sample_time: Instant,
}

pub(super) fn remaining(animator: &SmoothWheelAnimator) -> Option<f32> {
    let [entry] = animator.entries.as_slice() else {
        return None;
    };
    (entry.target.is_none() && entry.rem_x == 0. && entry.rem_y.is_finite()).then_some(entry.rem_y)
}

impl Progress {
    pub fn reconcile(self, tab: &mut Tab) {
        let Some(rem) = remaining(&tab.smooth_scroll) else {
            return;
        };
        let delta = self.y - tab.scroll_y;
        // A script may have scrolled, cancelled, or replaced this gesture.
        // Never roll back a newer position already reached by the owner.
        if (tab.scroll_y + rem - self.target).abs() > 0.01
            || delta * rem <= 0.
            || tab.root_scroll_locked(false)
        {
            return;
        }
        tab.scroll_by(0., delta);
        if (tab.scroll_y - self.y).abs() < 0.01 {
            // The strip can be shorter than a large wheel impulse. Keep the
            // unpainted distance for the next turn, including fractional input.
            let remaining = self.target - self.y;
            if remaining.abs() < 0.5 {
                tab.smooth_scroll.cancel_target(None);
            } else if let Some(entry) = tab.smooth_scroll.entries.first_mut() {
                entry.rem_y = remaining;
                entry.last_step_at = Some(self.sample_time);
            }
        }
    }
}

impl Scroll {
    pub fn capture(
        tab: &mut Tab,
        frame: &Frame,
        caret: bool,
    ) -> Option<Self> {
        let rem = remaining(&tab.smooth_scroll)?;
        if rem.abs() < 6.
            || tab.scroll_y.fract() != 0.
            || tab.root_scroll_locked(false)
            || tab.needs_style_and_layout
            || tab.reduced_motion
            || tab.select_popup.is_some()
            || !tab.sel_rects.is_empty()
            || !tab.search_matches.is_empty()
            || tab.inspected_node.is_some()
            || tab.has_fixed_bg
            || u64::from(frame.w) * u64::from(frame.h) > 4_194_304
        {
            return None;
        }
        // Only use a buffer for which the normal scroll blitter proved a
        // stationary, opaque shell. A translucent or sticky overlay that needs
        // repainting at every step remains entirely on the document thread.
        let retained = tab.retained_scroll_bufs.iter().find(|b| {
            b.buf_ptr == frame.pixels_slice().as_ptr() as usize
                && b.nav_gen == tab.nav_generation
                && b.scroll_y == tab.scroll_y
                && b.paint_epoch == tab.paint_epoch
                && b.fixed_sticky_rects.is_empty()
                && b.vp_x == 0
                && b.vp_y == 0
                && b.vp_w == frame.w as i32
                && b.vp_h == frame.h as i32
        })?;
        let z = tab.zoom;
        let sr = retained.scroll_subrect;
        let bounds = [sr.x * z, sr.y * z, sr.right() * z, sr.bottom() * z];
        if !bounds.iter().all(|v| v.fract() == 0. && *v >= 0.) {
            return None;
        }
        let [left, top, right, bottom] = bounds.map(|v| v as usize);
        if right > frame.w as usize
            || bottom > frame.h as usize
            || right <= left
            || bottom <= top + 16
        {
            return None;
        }
        let target = tab.scroll_y + rem;
        let limit = (bottom - top - 8).min(384) as i32;
        let end = target.round().clamp(0., tab.max_scroll_y().floor());
        let travel = ((end - tab.scroll_y) as i32).clamp(-limit, limit);
        let end = tab.scroll_y + travel as f32;
        if travel.unsigned_abs() < 6 {
            return None;
        }
        let layout = tab.layout.as_ref()?;
        let offsets = ScrollAxes {
            x: &tab.elem_scroll_x,
            y: &tab.elem_scroll_y,
        };
        // A tracking or player iframe outside both viewports does not
        // participate in the scroll. A visible one has its own surface.
        for id in tab.frames.surfaces.keys().copied() {
            for y in [tab.scroll_y, end] {
                let r = layout.node_viewport_rect(id, tab.scroll_x / z, y / z, Some(&offsets))?;
                if r.width > 0.
                    && r.height > 0.
                    && r.right() > 0.
                    && r.bottom() > 0.
                    && r.x < layout.viewport_width
                    && r.y < layout.viewport_height
                {
                    return None;
                }
            }
        }
        let last = layout.scroll_blit_fixed_plan(tab.scroll_x / z, end / z, Some(&offsets))?;
        if last.scroll_subrect != sr || !last.overlay_rects.is_empty() {
            return None;
        }
        let vp = Rect {
            x: 0.,
            y: 0.,
            width: frame.w as f32,
            height: frame.h as f32,
        };
        let video = tab.promoted_video_node.is_some();
        if let Some(id) = tab.promoted_video_node {
            let (current, overlay) = tab.resolve_gpu_video_overlay(vp)?;
            let (dst, clip) = layout.video_overlay_geometry(
                id,
                (overlay.frame.width, overlay.frame.height),
                vp,
                tab.scroll_x,
                end,
                z,
                Some(&offsets),
            )?;
            let mut shifted = overlay.dst_rect;
            shifted.y -= travel as f32;
            let mut visible = overlay.clip_rect;
            visible.y -= travel as f32;
            let lower = visible.bottom().min(vp.height);
            visible.y = visible.y.max(0.);
            visible.height = lower - visible.y;
            // Newly uncovered video, sticky players and changed ancestor
            // clips need a new committed video geometry.
            if current != id || shifted != dst || visible != clip {
                return None;
            }
        }
        let js = tab.js.as_mut()?;
        if !js.doc.fullscreen.is_empty() || !js.doc.modal_dialogs.is_empty() {
            return None;
        }
        let rows = travel.unsigned_abs() as usize;
        let edge_y = if travel > 0 { bottom - rows } else { top };
        let caret_rect = ferrum_js::content_editable::focused_caret_rect(js, layout, z);
        let animation_time_ms = js.now_ms();
        let strip = Rect {
            x: left as f32,
            y: edge_y as f32,
            width: (right - left) as f32,
            height: rows as f32,
        };
        // Record only the exposed strip. The compositor rasterizes it once
        // and reveals successive slices, without a DOM, JS or image lookups.
        let mut painter = Painter::new(frame.w, frame.h);
        painter.begin_recording();
        paint_dirty_rects_with_sprites(
            Some(&tab.svg_sprites),
            &mut painter,
            &mut js.fonts,
            PaintWebpageParams {
                doc: &js.doc,
                layout,
                styles: &tab.styles,
                images: &tab.images,
                frame_surfaces: Some(&tab.frames.surfaces),
                svg_cache: &mut tab.svg_cache,
                viewport_rect: vp,
                scroll_x: tab.scroll_x,
                scroll_y: end,
                zoom: z,
                animation_time_ms,
                focused_node: tab.interaction.focused,
                caret_visible: caret,
                caret_rect,
                search_matches: &[],
                active_match_idx: None,
                selection_rects: &[],
                inspected_node: None,
                elem_scroll_y: Some(&offsets),
            },
            &[strip],
        );
        let commands = painter.finish_recording()?;
        painter.pixels.copy_from_slice(frame.pixels_slice());
        Some(Self {
            painter,
            animator: tab.smooth_scroll.clone(),
            region: (left, top, right, bottom),
            start: tab.scroll_y,
            target,
            travel,
            shifted: 0,
            sample_time: Instant::now(),
            edge: Vec::new(),
            commands: Some(commands),
            video,
        })
    }

    pub fn progress(&self) -> Progress {
        Progress {
            y: self.start + self.shifted as f32,
            target: self.target,
            sample_time: self.sample_time,
        }
    }

    pub fn video_shift(&self) -> i32 {
        if self.video { -self.shifted } else { 0 }
    }

    pub fn advance(&mut self, now: Instant) -> bool {
        if self.shifted == self.travel {
            return false;
        }
        let Some((_, _, _, _, dy)) = self.animator.advance(now) else {
            return false;
        };
        let (left, top, right, bottom) = self.region;
        let stride = self.painter.width as usize;
        let rows = self.travel.unsigned_abs() as usize;
        if let Some(commands) = self.commands.take() {
            let edge_y = if self.travel > 0 { bottom - rows } else { top };
            self.edge.resize(stride * rows, 0);
            commands.replay_band(edge_y as i32, &mut self.edge, self.painter.width, false);
        }
        let offset = self.shifted.unsigned_abs() as usize;
        let count = (dy.abs() as usize).min(rows - offset);
        if count == 0 {
            return false;
        }
        let (src, dst) = if self.travel > 0 {
            (offset, bottom - count)
        } else {
            (rows - offset - count, top)
        };
        let step = self.travel.signum() * count as i32;
        self.painter
            .scroll_rect_y(left, top, right - left, bottom - top, step as isize);
        for row in 0..count {
            let a = (src + row) * stride;
            let b = (dst + row) * stride;
            self.painter.pixels[b + left..b + right]
                .copy_from_slice(&self.edge[a + left..a + right]);
        }
        self.shifted += step;
        self.sample_time = now;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(dy: f32, extra: &str) -> (Tab, FontSystem, Frame, Rect) {
        let mut storage = BrowserStorage::in_memory();
        storage.settings.reduced_motion = crate::storage::ReducedMotionPreference::Off;
        let url = Url::parse("about:blank").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 400., 240.);
        let rows = "<div>one</div><div>two</div><div>three</div>".repeat(40);
        tab.install_html_document(
            url,
            format!(
                r#"<!doctype html><style>
            body {{margin:0; background:white}}
            div {{height:33px;background:#9cb}}
            div:nth-child(odd) {{background:#b78}}
            header {{position:fixed;left:0;right:0;top:0;height:32px;background:#246;z-index:99}}
            {extra}</style>{rows}<header>title</header>"#
            ),
            None,
            None,
            &mut storage,
        );
        tab.tick(&mut storage);
        let mut fonts = FontSystem::new();
        tab.ensure_layout(&mut fonts);
        tab.set_smooth_wheel_enabled(true);
        tab.scroll_by(0., 320.);
        let vp = Rect {
            x: 0.,
            y: 0.,
            width: 400.,
            height: 240.,
        };
        tab.scroll_at(vp, 100., 100., 0., dy);
        let mut p = Painter::new(400, 240);
        tab.paint(&mut p, &mut fonts, vp, false);
        (tab, fonts, Frame::from_owned(400, 240, p.pixels, 1), vp)
    }

    #[test]
    fn accepted_scroll_matches_full_paints_in_both_directions() {
        for delta in [140., -140.] {
            let (mut tab, mut fonts, frame, vp) = scene(delta, "");
            let mut layer = Scroll::capture(&mut tab, &frame, false).unwrap();
            let start = layer.animator.entries[0].last_step_at.unwrap();
            let mut n = 0;
            for k in 1..=24 {
                if !layer.advance(start + FRAME_PERIOD * k) {
                    break;
                }
                let sample = layer.progress();
                sample.reconcile(&mut tab);
                let mut p = Painter::new(400, 240);
                tab.retained_scroll_bufs.clear();
                tab.paint(&mut p, &mut fonts, vp, false);
                assert_eq!(tab.scroll_y, layer.start + layer.shifted as f32);
                let diff = p
                    .pixels
                    .iter()
                    .zip(&layer.painter.pixels)
                    .position(|(a, b)| a != b);
                assert_eq!(diff, None, "first differing pixel, delta={delta}, step={k}");
                n += 1;
            }
            assert!(n > 3);
            assert_eq!(tab.scroll_y, 320. + delta);
            assert!(!tab.has_active_smooth_scroll());
        }
    }

    #[test]
    fn preview_preserves_accepted_travel_and_discards_only_reversed_tail() {
        for dy in [110., -110.] {
            let (mut tab, _, _, vp) = scene(140., "");
            let start = tab.scroll_y;
            let pending = remaining(&tab.smooth_scroll).unwrap();
            assert!(pending > 0.);
            tab.scroll_at(vp, 100., 100., 0., dy);
            tab.settle_previewed_root();
            let expected = start + dy + if dy > 0. { pending } else { 0. };
            assert_eq!(tab.scroll_y, expected);
            assert!(!tab.has_active_smooth_scroll());
        }
    }

    #[test]
    fn capped_strip_preserves_the_rest_of_a_large_impulse() {
        let (mut tab, _, frame, _) = scene(1200., "");
        let mut layer = Scroll::capture(&mut tab, &frame, false).unwrap();
        let start = layer.animator.entries[0].last_step_at.unwrap();
        let target = tab.scroll_y + remaining(&tab.smooth_scroll).unwrap();
        assert!(layer.advance(start + Duration::from_millis(80)));
        layer.progress().reconcile(&mut tab);
        assert_eq!(
            tab.scroll_y + remaining(&tab.smooth_scroll).unwrap(),
            target
        );
        for step in 1..=30 {
            tab.advance_smooth_scroll(start + Duration::from_millis(80) + FRAME_PERIOD * step);
        }
        assert_eq!(tab.scroll_y, target);
    }

    #[test]
    fn newer_scroll_and_overlapping_layers_keep_authority() {
        let (mut tab, _, frame, _) = scene(140., "header{opacity:0.5}");
        assert!(Scroll::capture(&mut tab, &frame, false).is_none());
        let (mut tab, _, frame, _) = scene(140., "");
        let mut layer = Scroll::capture(&mut tab, &frame, false).unwrap();
        assert!(layer.advance(Instant::now() + FRAME_PERIOD));
        tab.smooth_scroll.cancel();
        tab.scroll_by(0., -10.);
        let y = tab.scroll_y;
        layer.progress().reconcile(&mut tab);
        assert_eq!(tab.scroll_y, y);
        assert!(!tab.has_active_smooth_scroll());
    }
}
