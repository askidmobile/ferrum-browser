//! Composite a committed root backing with a fixed foreground or an
//! independently animated region that moves with the document.
//! New wheel input is previewed only while it is still in the document's
//! queue. No event is removed, acknowledged or dispatched by this thread.
use super::*;

const MARGIN: u32 = 384;
// Keep a longer display list for a wheel gesture, not a large bitmap.
// Only bands intersecting the current viewport retain pixels.
const BAND_ROWS: usize = 192;
const MAX_TRAVEL: u32 = 12_288;
const MAX_RECORDING_BYTES: usize = 8 << 20;

fn root_hit(tab: &mut Tab, (vp, x, y): (Rect, f32, f32), scroll_y: f32) -> bool {
    if !vp.contains(x, y) || tab.frame_at(vp, x, y).is_some() {
        return false;
    }
    let (Some(layout), Some(js)) = (&tab.layout, &mut tab.js) else {
        return false;
    };
    let offsets = ScrollAxes {
        x: &tab.elem_scroll_x,
        y: &tab.elem_scroll_y,
    };
    let scroll = (tab.scroll_x, scroll_y);
    let (hit, targets) = layout.wheel_hit_and_targets(
        &js.doc,
        &tab.styles,
        Some(&tab.svg_sprites),
        vp,
        (x, y),
        scroll,
        tab.zoom,
        &offsets,
        (0., 1.),
    );
    let target = hit
        .map(|h| h.0)
        .or_else(|| js.doc.body())
        .or_else(|| js.doc.document_element());
    targets[1].is_none()
        && !js.has_non_passive_wheel_listener(target)
        && layout.wheel_targets(vp, (x, y), scroll, tab.zoom, &offsets, (0., -1.))[1].is_none()
}

struct Strip {
    rows: usize,
    commands: Option<ferrum_render::PaintDisplayList>,
    bands: Vec<Option<Vec<u32>>>,
    y: i32,
}

impl Strip {
    fn copy_rows(&mut self, start: usize, dst: &mut [u32], width: usize) {
        let end = start + dst.len() / width;
        debug_assert!(end <= self.rows);
        for (n, slot) in self.bands.iter_mut().enumerate() {
            let row = n * BAND_ROWS;
            let bottom = (row + BAND_ROWS).min(self.rows);
            let first = start.max(row);
            let last = end.min(bottom);
            if first >= last {
                *slot = None;
                continue;
            }
            let pixels = slot.get_or_insert_with(|| {
                let mut band = vec![0; (bottom - row) * width];
                self.commands.as_ref().unwrap().replay_band(
                    self.y + row as i32,
                    &mut band,
                    width as u32,
                    false,
                );
                band
            });
            dst[(first - start) * width..(last - start) * width]
                .copy_from_slice(&pixels[(first - row) * width..(last - row) * width]);
        }
    }
}

pub(super) struct Pan {
    pub painter: Painter,
    backing: Vec<u32>,
    overlay: Option<Scene>,
    header: Option<(usize, ferrum_render::PaintDisplayList)>,
    above: Strip,
    below: Strip,
    start: f32,
    max: f32,
    preview: bool,
    point: Option<(Rect, f32, f32)>,
    top_hit: bool,
    bottom_hit: bool,
    verified_radius: f32,
    offset: i32,
    animator: SmoothWheelAnimator,
    accepted: i32,
    target: Option<f32>,
    sampled: Instant,
    preview_time: Option<Instant>,
}

impl Pan {
    pub fn capture(
        tab: &mut Tab,
        frame: &Frame,
        caret: bool,
        recent: bool,
        wheel: Option<(Rect, f32, f32)>,
        tracks: &mut Tracks,
    ) -> Option<Self> {
        if tab.needs_style_and_layout
            || !tab.smooth_wheel_enabled
            || tab.inspected_node.is_some()
            || tab.select_popup.is_some()
            || tab.root_scroll_locked(false)
            || tab.has_fixed_bg
            || tab.scroll_x != 0.
            || !tab.sel_rects.is_empty()
            || !tab.search_matches.is_empty()
            || !tab.elem_scroll_y.is_empty()
            || !tab.elem_scroll_x.is_empty()
            || !tab.frames.surfaces.is_empty()
            || tab.promoted_video_node.is_some()
            || frame.h < 32
            || frame.w as u64 * frame.h as u64 > 4_194_304
        {
            return None;
        }
        // Keep the fractional origin at the bottom of a zoomed document.
        // All displacements relative to this raster remain whole pixels.
        let max = tab.max_scroll_y();
        if max < 1. || tab.scroll_y < 0. || tab.scroll_y > max {
            return None;
        }
        let target = if tab.smooth_scroll.is_active() {
            Some(tab.scroll_y + scroll::remaining(&tab.smooth_scroll)?)
        } else {
            None
        };
        let js = tab.js.as_mut()?;
        if !js.doc.fullscreen.is_empty() || !js.doc.modal_dialogs.is_empty() {
            return None;
        }
        let animated = tracks.get_or_init(|| js.compositor_animations()).is_some();
        if !animated && !recent {
            return None;
        }
        // An iframe with no surface cannot receive wheel input (frame_at).
        // For an unrelated cancelable listener, validate the actual hit
        // on the committed layout and restrict prediction to that point.
        let anywhere = !js.wheel_may_cancel();
        let fixed = if animated {
            Scene::capture_mode(tab, frame, None, true, tracks)
        } else {
            None
        };
        let layout = tab.layout.as_ref()?;
        let simple = fixed.is_some()
            || layout.independent_root_plane(
                (tab.scroll_x, tab.scroll_y),
                tab.zoom,
                &HashSet::new(),
            );
        let point = if anywhere && simple {
            None
        } else {
            wheel.filter(|&p| root_hit(tab, p, tab.scroll_y))
        };
        let preview = (anywhere && simple) || point.is_some();
        if fixed.is_none() && (!recent || !preview) {
            return None;
        }
        // At the end of a feed a wheel packet can reach the boundary
        // while JS is still running. Validate the hit at the landing point
        // too so that a following reversal need not wait for another frame.
        let short = MARGIN.min(frame.h - 1).min(1_048_576 / frame.w.max(1));
        let margin = if wheel.is_some() {
            MAX_TRAVEL.min((16 << 20) / frame.w.max(1)).max(short)
        } else {
            short
        } as f32;
        let top_hit = point.is_some_and(|p| {
            tab.scroll_y <= margin && (tab.scroll_y == 0. || root_hit(tab, p, 0.))
        });
        let bottom_hit = point.is_some_and(|p| {
            max - tab.scroll_y <= margin && (tab.scroll_y == max || root_hit(tab, p, max))
        });
        let layout = tab.layout.as_ref()?;
        let header_rows = if simple {
            0
        } else {
            layout
                .fixed_header_rows((tab.scroll_x, tab.scroll_y), tab.zoom)?
                .min(frame.h)
        };
        let overlay = if animated && fixed.is_none() {
            // Only replay a document-space region entirely below the header.
            // Without a confirmed wheel point the normal animation layer
            // remains the cheaper choice on a non-scrolling page.
            wheel?;
            Scene::capture_mode(tab, frame, None, false, tracks)
                .filter(|scene| scene.regions.iter().all(|r| r.y >= header_rows as f32))
        } else {
            fixed
        };
        let js = tab.js.as_mut()?;
        let mut verified_radius = 0.;
        // During a long callback the queue can contain down/up/down
        // packets at the end of a feed. A point test alone cannot cover
        // the second reversal. Prove a short range around the committed
        // point instead, falling back to the exact tests if uncertain.
        if let Some((rect, x, y)) = point
            && tab.scroll_y.min(max - tab.scroll_y) <= MARGIN as f32
            && (anywhere
                || !js.has_non_passive_wheel_listener(
                    js.doc.body().or_else(|| js.doc.document_element()),
                ))
            && layout.root_wheel_band(
                (tab.scroll_x, tab.scroll_y),
                tab.zoom,
                (x - rect.x, y - rect.y),
                MARGIN as f32,
                |id| {
                    anywhere
                        || (!js.doc.as_element(id).is_some_and(|el| el.tag_name == "svg")
                            && !js.has_non_passive_wheel_listener(Some(id)))
                },
            )
        {
            verified_radius = MARGIN as f32;
        }
        let vp = Rect {
            x: 0.,
            y: 0.,
            width: frame.w as f32,
            height: frame.h as f32,
        };
        let mut painter = Painter::new(frame.w, frame.h);
        painter.pixels.copy_from_slice(frame.pixels_slice());
        let caret_rect =
            ferrum_js::content_editable::focused_caret_rect(js, layout, tab.zoom);
        let animation_time_ms = tab.last_paint_animation_time_ms;
        let mut paint = |painter: &mut Painter, y, regions: &[Rect], fixed| {
            ferrum_layout::paint_plane(
                Some(&tab.svg_sprites),
                painter,
                &mut js.fonts,
                PaintWebpageParams {
                    doc: &js.doc,
                    layout,
                    styles: &tab.styles,
                    images: &tab.images,
                    frame_surfaces: None,
                    svg_cache: &mut tab.svg_cache,
                    viewport_rect: Rect {
                        height: painter.height as f32,
                        ..vp
                    },
                    scroll_x: 0.,
                    scroll_y: y,
                    zoom: tab.zoom,
                    animation_time_ms,
                    focused_node: tab.interaction.focused,
                    caret_visible: caret,
                    caret_rect,
                    search_matches: &[],
                    active_match_idx: None,
                    selection_rects: &[],
                    inspected_node: None,
                    elem_scroll_y: None,
                },
                regions,
                Some(fixed),
            );
        };
        // Reconstruct the pixels obscured by the fixed foreground only.
        if let Some(scene) = &overlay
            && scene.foreground
        {
            paint(&mut painter, tab.scroll_y, &scene.regions, false);
        }
        let header = if header_rows > 0 {
            let band = [Rect {
                height: header_rows as f32,
                ..vp
            }];
            paint(&mut painter, tab.scroll_y, &band, false);
            painter.begin_recording();
            paint(&mut painter, tab.scroll_y, &band, true);
            Some((
                header_rows as usize * frame.w as usize,
                painter.finish_recording()?,
            ))
        } else {
            None
        };
        let mut strip = |distance: i32| -> Option<Strip> {
            let rows = distance.unsigned_abs() as usize;
            let height = frame.h.max(rows as u32);
            let y = if distance > 0 {
                height as i32 - distance
            } else {
                0
            };
            let origin = if distance > 0 {
                tab.scroll_y + frame.h as f32 - y as f32
            } else {
                tab.scroll_y + distance as f32
            };
            let commands = if rows == 0 {
                None
            } else {
                let list = Painter::record_display_list(frame.w, height, |out| {
                    paint(
                        out,
                        origin,
                        &[Rect {
                            y: y as f32,
                            height: rows as f32,
                            ..vp
                        }],
                        false,
                    );
                })?;
                if list.buffer_bytes() > MAX_RECORDING_BYTES {
                    return None;
                }
                Some(list)
            };
            Some(Strip {
                rows,
                commands,
                bands: (0..rows.div_ceil(BAND_ROWS)).map(|_| None).collect(),
                y,
            })
        };
        let mut capture = |travel: f32| {
            let distance = travel.clamp(-margin, margin) as i32;
            strip(distance).or_else(|| {
                if distance.unsigned_abs() <= short {
                    None
                } else {
                    strip(distance.signum() * short as i32)
                }
            })
        };
        let above = capture(-tab.scroll_y)?;
        let below = capture(max - tab.scroll_y)?;
        let backing = painter.pixels.clone();
        if let Some((len, _)) = &header {
            painter.pixels[..*len].copy_from_slice(&frame.pixels_slice()[..*len]);
        }
        Some(Self {
            painter,
            backing,
            overlay,
            header,
            above,
            below,
            start: tab.scroll_y,
            max,
            preview,
            point,
            top_hit,
            bottom_hit,
            verified_radius,
            offset: 0,
            animator: tab.smooth_scroll.clone(),
            accepted: 0,
            target,
            sampled: Instant::now(),
            preview_time: None,
        })
    }

    pub fn accepted(&self) -> bool {
        self.target.is_some()
    }

    pub fn progress(&self) -> Option<scroll::Progress> {
        Some(scroll::Progress {
            y: self.start + self.accepted as f32,
            target: self.target?,
            sample_time: self.sampled,
        })
    }

    pub fn y(&self) -> f32 {
        self.start + self.offset as f32
    }

    pub fn previewing(&self) -> bool {
        self.offset != self.accepted
    }

    fn pending(&self, pipe: &Pipe) -> Option<f32> {
        if !self.preview || !pipe.motion_input_pending() {
            return None;
        }
        let state = pipe.lock();
        let mut y = self.start + self.accepted as f32;
        let mut wheel = false;
        for input in &state.input {
            match input {
                Input::Wheel(vp, x, y_pos, dx, dy, mods)
                    if *dx == 0.
                        && dy.is_finite()
                        && !mods.ctrl
                        && !mods.shift
                        && !mods.alt
                        && vp.width == self.painter.width as f32
                        && vp.height == self.painter.height as f32
                        && self.point.is_none_or(|p| p == (*vp, *x, *y_pos))
                        && vp.contains(*x, *y_pos) =>
                {
                    wheel = true;
                    y = (y + dy).clamp(0., self.max);
                    // Stop before reaching any unverified target.
                    if self.point.is_some()
                        && (y - self.start).abs() > self.verified_radius
                        && !(y == 0. && self.top_hit)
                        && !(y == self.max && self.bottom_hit)
                    {
                        break;
                    }
                }
                Input::Move(..) => (),
                _ => return None,
            }
        }
        wheel.then_some(y)
    }

    // Return None for an invalidated scene and Some(false) for a static
    // viewport still able to respond to the next impulse.
    pub fn sample(
        &mut self,
        pipe: &Pipe,
        fonts: &mut FontSystem,
        now: Instant,
        first: bool,
    ) -> Option<bool> {
        if first && let Some((len, commands)) = &self.header {
            let mut check = self.backing[..*len].to_vec();
            commands.replay_band(0, &mut check, self.painter.width, true);
            if check != self.painter.pixels[..*len] {
                return None;
            }
        }
        if first && let Some(scene) = &mut self.overlay {
            let base = scene.foreground.then_some(self.backing.as_slice());
            if !scene.validate_on(fonts, base) {
                return None;
            }
            // After validation both passes use one output surface.
            scene.painter.pixels = Vec::new();
        }
        let lo = -(self.above.rows as i32);
        let hi = self.below.rows as i32;
        // Compare the two positions from the *previous* sample. Advancing
        // the accepted animator first would mistake every eased step for a
        // pending preview and suppress both the scroll and the animation.
        let was_previewing = self.previewing();
        if let Some((_, _, _, _, dy)) = self.animator.advance(now) {
            self.accepted = (self.accepted + dy as i32).clamp(lo, hi);
            self.sampled = now;
        }
        let offset = match self.pending(pipe) {
            Some(y) => {
                let target = ((y - self.start).round() as i32).clamp(lo, hi);
                let last = self.preview_time.replace(now);
                // Show the first impulse and reversals immediately. Between
                // packets ease toward the latest coalesced position, never
                // integrating an already queued delta a second time.
                if was_previewing
                    && let Some(last) = last
                    && (target - self.offset).signum() == self.offset.signum()
                    && self.offset != 0
                {
                    let dt = now.saturating_duration_since(last).as_secs_f32();
                    let alpha = (1. - (-dt / 0.024).exp()).clamp(0.25, 1.);
                    let left = target - self.offset;
                    let step = ((left.abs() as f32 * alpha).round() as i32).max(1);
                    self.offset + left.signum() * step.min(left.abs())
                } else {
                    target
                }
            }
            // The owner has taken the input but has not yet retired this
            // scene. Don't publish the old position during that handoff.
            None if was_previewing && pipe.motion_input_pending() => self.offset,
            None if was_previewing => return Some(false),
            None => self.accepted,
        };
        if offset == self.offset && self.overlay.is_none() {
            return Some(false);
        }
        self.offset = offset;
        // Paint before moving the backing. The original clip and scroll
        // position still match the scene that passed pixel validation.
        if let Some(scene) = &mut self.overlay
            && !scene.foreground
        {
            std::mem::swap(&mut scene.painter.pixels, &mut self.backing);
            let ok = scene.advance(fonts, now);
            std::mem::swap(&mut scene.painter.pixels, &mut self.backing);
            if !ok {
                return None;
            }
        }
        let w = self.painter.width as usize;
        let len = self.backing.len();
        let rows = offset.unsigned_abs() as usize;
        let visible = rows.min(self.painter.height as usize);
        let cut = visible * w;
        let pixels = &mut self.painter.pixels;
        if offset < 0 {
            self.above
                .copy_rows(self.above.rows - rows, &mut pixels[..cut], w);
            pixels[cut..].copy_from_slice(&self.backing[..len - cut]);
        } else {
            pixels[..len - cut].copy_from_slice(&self.backing[cut..]);
            if cut > 0 {
                self.below
                    .copy_rows(rows - visible, &mut pixels[len - cut..], w);
            }
        }
        if let Some((len, commands)) = &self.header {
            commands.replay_band(0, &mut pixels[..*len], w as u32, true);
        }
        if let Some(scene) = &mut self.overlay
            && scene.foreground
        {
            std::mem::swap(&mut scene.painter.pixels, pixels);
            let ok = scene.advance(fonts, now);
            std::mem::swap(&mut scene.painter.pixels, pixels);
            if !ok {
                return None;
            }
        }
        Some(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn root(extra: &str) -> (Tab, Frame, FontSystem, Rect, Arc<Pipe>) {
        let mut storage = BrowserStorage::in_memory();
        storage.settings.reduced_motion = crate::storage::ReducedMotionPreference::Off;
        let url = Url::parse("about:blank").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 400., 240.);
        let rows = "<section>row</section><div>строка</div>".repeat(50);
        tab.install_html_document(url,format!(
            "<!doctype html><style>body{{margin:0}}section{{height:25px;background:#eef}}div{{height:36px;background:#aad}}</style><body>{extra}{rows}"
        ),None,None,&mut storage);
        let mut fonts = FontSystem::new();
        tab.set_smooth_wheel_enabled(true);
        tab.tick(&mut storage);
        tab.ensure_layout(&mut fonts);
        tab.scroll_by(0., 500.);
        let vp = Rect {
            x: 0.,
            y: 0.,
            width: 400.,
            height: 240.,
        };
        let mut p = Painter::new(400, 240);
        tab.paint(&mut p, &mut fonts, vp, false);
        let pipe = Pipe::new(View {
            w: 400,
            h: 240,
            visible: true,
            focused: true,
            dark: false,
            reduced_motion: false,
            preserve_net_log: false,
            lang: crate::i18n::Language::En,
            caret: false,
            panel: None,
            gpu_video: false,
        });
        (
            tab,
            Frame::from_owned(400, 240, p.pixels, 1),
            fonts,
            vp,
            pipe,
        )
    }

    #[test]
    fn continuous_wheel_replays_multiple_viewports_with_a_bounded_raster() {
        let (mut tab, frame, mut fonts, vp, pipe) = root(
            "<header style='position:fixed;top:0;left:0;right:0;height:32px;background:rgba(30,10,10,.7);z-index:10'>fixed</header>",
        );
        let point = (vp, 135., 130.);
        let mut pan = Pan::capture(
            &mut tab,
            &frame,
            false,
            true,
            Some(point),
            &mut Tracks::new(),
        )
        .unwrap();
        let now = Instant::now();
        for (i, delta) in [100., 190., 380., 720., 1305., 1900., 1200., 172., -480., 0.]
            .into_iter()
            .enumerate()
        {
            {
                let mut state = pipe.lock();
                state.input.clear();
                state.enqueue(Input::Wheel(
                    vp,
                    135.,
                    130.,
                    0.,
                    delta,
                    Modifiers::default(),
                ));
            }
            pipe.interrupt.request_yield();
            assert_eq!(
                pan.sample(
                    &pipe,
                    &mut fonts,
                    now + Duration::from_millis(16 * i as u64),
                    i == 0
                ),
                Some(true)
            );
            if i == 0 || delta == 0. {
                assert_eq!(pan.y(), 500. + delta);
            }
            let visible = pan
                .below
                .bands
                .iter()
                .flatten()
                .map(Vec::len)
                .sum::<usize>();
            assert!(visible <= frame.w as usize * (frame.h as usize + 2 * BAND_ROWS));
            tab.set_scroll_position(pan.y());
            tab.retained_scroll_bufs.clear();
            let mut expected = Painter::new(frame.w, frame.h);
            tab.paint(&mut expected, &mut fonts, vp, false);
            let mismatch = pan
                .painter
                .pixels
                .iter()
                .zip(&expected.pixels)
                .position(|(a, b)| a != b);
            assert_eq!(mismatch, None, "scroll {delta}");
        }
    }

    #[test]
    fn pending_wheel_does_not_drain_input_and_matches_root_pixels() {
        for dy in [-90., 120., 700.] {
            let (mut tab, frame, mut fonts, vp, pipe) = root("");
            let mut pan = Pan::capture(&mut tab, &frame, false, true, None, &mut Tracks::new())
                .expect("single root");
            pipe.lock()
                .enqueue(Input::Wheel(vp, 135., 130., 0., dy, Modifiers::default()));
            pipe.interrupt.request_yield();
            assert_eq!(
                pan.sample(&pipe, &mut fonts, Instant::now(), true),
                Some(true)
            );
            assert_eq!(pipe.lock().input.len(), 1);
            assert_eq!(tab.scroll_y, 500.);
            assert_eq!(pan.y(), 500. + dy.clamp(-239., 239.));
            tab.scroll_by(0., pan.y() - tab.scroll_y);
            let mut expected = Painter::new(400, 240);
            tab.retained_scroll_bufs.clear();
            tab.paint(&mut expected, &mut fonts, vp, false);
            let mismatch = pan
                .painter
                .pixels
                .iter()
                .zip(&expected.pixels)
                .position(|(p, q)| p != q);
            assert_eq!(mismatch, None, "delta {dy}");
        }
    }

    #[test]
    fn accepted_steps_advance_without_pending_wheel_packets() {
        let (mut tab, _, mut fonts, vp, pipe) = root("");
        tab.scroll_at(vp, 135., 130., 0., 160.);
        let mut p = Painter::new(400, 240);
        tab.paint(&mut p, &mut fonts, vp, false);
        let frame = Frame::from_owned(400, 240, p.pixels, 2);
        let mut pan = Pan::capture(
            &mut tab,
            &frame,
            false,
            true,
            Some((vp, 135., 130.)),
            &mut Tracks::new(),
        )
        .unwrap();
        assert!(pan.accepted());
        let start = tab.scroll_y;
        let now = Instant::now();
        for i in 1..=32 {
            pan.sample(
                &pipe,
                &mut fonts,
                now + Duration::from_millis(i * 16),
                i == 1,
            )
            .unwrap();
            assert!(!pan.previewing());
            assert!(pan.y() > start);
            if pan.y() == 660. {
                break;
            }
        }
        assert_eq!(pan.y(), 660.);
        pan.progress().unwrap().reconcile(&mut tab);
        assert_eq!(tab.scroll_y, 660.);
    }

    #[test]
    fn anchored_wheel_replays_the_header_and_checks_the_hit_path() {
        let html = "<header onwheel='return false' style='position:fixed;inset:0 0 auto;height:32px;z-index:10;background:rgba(50,0,0,0.7)'>title</header>";
        for delta in [-89., 100.] {
            let (mut tab, frame, mut fonts, vp, pipe) = root(html);
            assert!(tab.js.as_mut().unwrap().wheel_may_cancel());
            let blocked = (vp, 145., 14.);
            assert!(!root_hit(&mut tab, blocked, 500.));
            assert!(
                Pan::capture(
                    &mut tab,
                    &frame,
                    false,
                    true,
                    Some(blocked),
                    &mut Tracks::new()
                )
                .is_none()
            );
            let point = (vp, 155., 124.);
            let mut pan = Pan::capture(
                &mut tab,
                &frame,
                false,
                true,
                Some(point),
                &mut Tracks::new(),
            )
            .expect("non-blocking document path");
            assert!(pan.header.is_some());
            pipe.lock()
                .enqueue(Input::Wheel(vp, 145., 14., 0., delta, Modifiers::default()));
            pipe.interrupt.request_yield();
            assert_eq!(
                pan.sample(&pipe, &mut fonts, Instant::now(), true),
                Some(false)
            );
            pipe.lock().input.clear();
            pipe.lock().enqueue(Input::Wheel(
                vp,
                point.1,
                point.2,
                0.,
                delta,
                Modifiers::default(),
            ));
            assert_eq!(
                pan.sample(&pipe, &mut fonts, Instant::now(), false),
                Some(true)
            );
            assert_eq!(pipe.lock().input.len(), 1);
            assert_eq!(pan.y(), 500. + delta);
            tab.scroll_by(0., delta);
            let mut expected = Painter::new(frame.w, frame.h);
            tab.paint(&mut expected, &mut fonts, vp, false);
            assert_eq!(
                pan.painter
                    .pixels
                    .iter()
                    .zip(&expected.pixels)
                    .position(|(a, b)| a != b),
                None
            );
        }
    }

    #[test]
    fn reversal_uses_the_listener_path_at_the_new_edge() {
        for blocked in [false, true] {
            let (mut tab, _, mut fonts, vp, pipe) = root(if blocked {
                "<aside onwheel='return false' style='position:absolute;top:2810px;left:0;width:300px;height:32px;z-index:4'></aside>"
            } else {
                "<aside onwheel='return false' style='position:absolute;top:10px;left:0;width:300px;height:32px'></aside>"
            });
            let max = tab.max_scroll_y();
            tab.scroll_by(0., max - tab.scroll_y - 120.);
            let mut painter = Painter::new(400, 240);
            tab.paint(&mut painter, &mut fonts, vp, false);
            let frame = Frame::from_owned(400, 240, painter.pixels, 3);
            let point = (vp, 100., 20.);
            let mut pan = Pan::capture(
                &mut tab,
                &frame,
                false,
                true,
                Some(point),
                &mut Tracks::new(),
            )
            .unwrap();
            assert_eq!(pan.bottom_hit, !blocked);
            for delta in [180., -80.] {
                pipe.lock().enqueue(Input::Wheel(
                    vp,
                    point.1,
                    point.2,
                    0.,
                    delta,
                    Modifiers::default(),
                ));
            }
            pipe.interrupt.request_yield();
            assert_eq!(
                pan.sample(&pipe, &mut fonts, Instant::now(), true),
                Some(true)
            );
            assert_eq!(pan.y(), if blocked { max } else { max - 80. });
            assert_eq!(pipe.lock().input.len(), 2);
        }
    }

    #[test]
    fn repeated_reversals_only_cross_verified_hit_paths() {
        for (obstacle, blocked) in [
            ("", false),
            ("onwheel='return false'", true),
            ("style='overflow:auto'", true),
        ] {
            let mut extra = String::from(
                "<header onwheel='return false' style='position:fixed;top:0;width:100%;height:24px;z-index:9'>header</header>",
            );
            if blocked {
                extra.push_str(&format!("<style>aside{{position:absolute;left:0;top:2800px;width:200px;height:48px;z-index:4}}</style><aside {obstacle}><div></div><div></div></aside>"));
            }
            let (mut tab, _, mut fonts, vp, pipe) = root(&extra);
            tab.scroll_by(0., 10000.);
            let start = tab.scroll_y;
            let mut p = Painter::new(400, 240);
            tab.paint(&mut p, &mut fonts, vp, false);
            let frame = Frame::from_owned(400, 240, p.pixels, 2);
            let mut pan = Pan::capture(
                &mut tab,
                &frame,
                false,
                true,
                Some((vp, 115., 130.)),
                &mut Tracks::new(),
            )
            .unwrap();
            for dy in [-120., 100., -40.] {
                pipe.lock()
                    .enqueue(Input::Wheel(vp, 115., 130., 0., dy, Modifiers::default()));
            }
            pipe.interrupt.request_yield();
            assert_eq!(
                pan.sample(&pipe, &mut fonts, Instant::now(), true),
                Some(true)
            );
            assert_eq!(pan.y(), start - if blocked { 120. } else { 60. });
            assert_eq!(pipe.lock().input.len(), 3);
        }
    }

    #[test]
    fn only_unambiguous_wheels_use_a_committed_plane() {
        for html in [
            "<script>window.addEventListener('wheel',e=>e.preventDefault(),{passive:false})</script>",
            "<p onwheel='return false'>test</p>",
            "<article style='height:25px;overflow:auto'><div></div><div></div></article>",
            "<aside style='position:sticky;top:0'>moving boundary</aside>",
        ] {
            let (mut tab, frame, _, _, _) = root(html);
            assert!(
                Pan::capture(&mut tab, &frame, false, true, None, &mut Tracks::new()).is_none(),
                "{html}"
            );
        }
        let (mut tab, frame, mut fonts, vp, pipe) =
            root("<script>window.addEventListener('wheel',()=>{},{passive:true})</script>");
        let mut pan =
            Pan::capture(&mut tab, &frame, false, true, None, &mut Tracks::new()).unwrap();
        for dy in [100., -100.] {
            pipe.lock()
                .enqueue(Input::Wheel(vp, 150., 130., 0., dy, Modifiers::default()));
        }
        assert_eq!(pipe.lock().input.len(), 2);
        pipe.interrupt.request_yield();
        pipe.lock().enqueue(Input::Scroll(1.));
        assert_eq!(
            pan.sample(&pipe, &mut fonts, Instant::now(), true),
            Some(false)
        );
    }
}
