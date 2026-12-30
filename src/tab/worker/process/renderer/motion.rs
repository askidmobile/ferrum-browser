//! Keep small, continuously animated regions moving when a page callback
//! occupies the renderer. Only committed data crosses this thread boundary.
//! The JS thread retains ownership of the timeline, events and hit testing.
use super::*;
use ferrum_layout::LayoutNode;
mod pan;
mod scroll;

const FRAME_PERIOD: Duration = Duration::from_nanos(16_666_667);
const RESERVED: u64 = 4096;
const MAX_AREA: f32 = 256. * 256.;

// One synchronous selection pass can try both the foreground plane and
// a document-space animation. Cache absence as well as a valid snapshot.
// Never share tracks between frames or across a script turn.
type Tracks = std::cell::OnceCell<Option<ferrum_js::CompositorAnimations>>;

struct Scene {
    motion: ferrum_js::CompositorAnimations,
    tree: LayoutTree,
    doc: Document,
    styles: HashMap<NodeId, ComputedStyle>,
    remap: HashMap<NodeId, NodeId>,
    targets: HashSet<NodeId>,
    scroll: (f32, f32),
    zoom: f32,
    animation_origin_ms: f64,
    animation_time_ms: f64,
    captured_at: Instant,
    regions: Vec<Rect>,
    painter: Painter,
    foreground: bool,
}

/// Keep just the animated boxes, their descendants and ancestor clips.
/// Never clone the page's script text, media buffers or entire DOM on a frame.
#[derive(Default)]
struct Fragment {
    doc: Document,
    styles: HashMap<NodeId, ComputedStyle>,
    remap: HashMap<NodeId, NodeId>,
    targets: HashSet<NodeId>,
    ancestors: HashSet<NodeId>,
    count: usize,
}

impl Fragment {
    fn needed(&self, node: &LayoutNode) -> bool {
        if let Some(id) = node.dom_node {
            self.targets.contains(&id) || self.ancestors.contains(&id)
        } else {
            node.pseudo_origin.is_none() && node.children().iter().any(|child| self.needed(child))
        }
    }

    fn branch(
        &mut self,
        doc: &Document,
        node: &LayoutNode,
        parent: NodeId,
        in_motion: bool,
    ) -> Option<LayoutNode> {
        self.count += 1;
        if self.count > 192 {
            return None;
        }
        // No image resources are transferred. A covered background image
        // might only become visible after the first animated sample.
        let has_image_url = |s: &ComputedStyle| {
            s.background_image_url.is_some()
                || s.mask_image_url.is_some()
                || s.content_url.is_some()
                || s.background_layers
                    .iter()
                    .any(|layer| matches!(layer.image, ferrum_css::BackgroundLayerImage::Url(_)))
        };
        if has_image_url(&node.style)
            || node.style.progress_webkit.as_deref().is_some_and(|p| {
                [p.bar.as_deref(), p.value.as_deref()]
                    .into_iter()
                    .flatten()
                    .any(has_image_url)
            })
            || node.style.meter_webkit.as_deref().is_some_and(|m| {
                [
                    m.bar.as_deref(),
                    m.optimum_value.as_deref(),
                    m.suboptimum_value.as_deref(),
                    m.even_less_good_value.as_deref(),
                ]
                .into_iter()
                .flatten()
                .any(has_image_url)
            })
        {
            return None;
        }
        let moving = in_motion || node.dom_node.is_some_and(|id| self.targets.contains(&id));
        if moving && (!node.text_runs.is_empty() || node.list_marker.is_some()) {
            return None;
        }
        let id = if let Some(id) = node.dom_node {
            let element = doc.as_element(id)?;
            if element.namespace != ferrum_html::Namespace::Html
                || matches!(
                    element.tag_name.as_str(),
                    "img"
                        | "iframe"
                        | "video"
                        | "canvas"
                        | "input"
                        | "audio"
                        | "textarea"
                        | "object"
                        | "select"
                )
            {
                return None;
            }
            let copy = self
                .doc
                .create_element(&element.tag_name, element.namespace, Vec::new());
            self.doc.append_child(parent, copy);
            self.remap.insert(id, copy);
            self.styles.insert(copy, node.style.clone());
            Some(copy)
        } else {
            None
        };
        let mut out = LayoutNode::new(id, node.style.clone());
        out.dims = node.dims.clone();
        out.is_fixed = node.is_fixed;
        for child in node.children() {
            // Skip unrelated generated decoration on an ancestor. It can
            // have no real DOM target below it. Inside the moving subtree
            // keep the already positioned decoration as a static box.
            if moving || self.needed(child) {
                out.add_child(self.branch(doc, child, id.unwrap_or(parent), moving)?);
            }
        }
        Some(out)
    }
}

impl Scene {
    fn overlaps(a: Rect, b: Rect) -> bool {
        a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
    }

    // Nested transforms form one dirty range. Distant loaders must not
    // include the unanimated content between them in the paint budget.
    fn include(regions: &mut Vec<Rect>, mut rect: Rect) {
        while let Some(i) = regions.iter().position(|&r| Self::overlaps(r, rect)) {
            rect = union_opt_rect(Some(rect), Some(regions.swap_remove(i))).unwrap();
        }
        regions.push(rect);
    }

    #[cfg(test)]
    fn capture(tab: &Tab, frame: &Frame, video: Option<Rect>) -> Option<Self> {
        Self::capture_mode(tab, frame, video, false, &mut Tracks::new())
    }

    fn capture_mode(
        tab: &Tab,
        frame: &Frame,
        video: Option<Rect>,
        foreground: bool,
        tracks: &mut Tracks,
    ) -> Option<Self> {
        let js = tab.js.as_ref()?;
        let tree = tab.layout.as_ref()?;
        if tab.needs_style_and_layout
            || tab.select_popup.is_some()
            || tab.inspected_node.is_some()
            || !tab.sel_rects.is_empty()
            || !tab.search_matches.is_empty()
            || !tab.elem_scroll_y.is_empty()
            || !tab.elem_scroll_x.is_empty()
            || !js.doc.fullscreen.is_empty()
            || !js.doc.modal_dialogs.is_empty()
            || frame.w as u64 * frame.h as u64 > 4_194_304
        {
            return None;
        }
        let motion = tracks.get_or_init(|| js.compositor_animations()).as_ref()?;
        let z = tab.zoom;
        let mut regions = Vec::new();
        let mut part = Fragment {
            doc: Document::new(),
            ..Default::default()
        };
        let layout_scroll = (tab.scroll_x / z, tab.scroll_y / z);
        for id in motion.targets() {
            // A rotation about the transform origin sweeps a stable disk in
            // placement space. Uncovered transforms keep the conservative
            // outset path and are skipped safely if it yields no rect.
            let rect = tree
                .node_rotation_viewport_rect(id, layout_scroll.0, layout_scroll.1, None)
                .or_else(|| {
                    let pad = tree.node_bounds.get(&id).map_or(0., |r| {
                        ((r.width.hypot(r.height) - r.width.min(r.height)) * 0.5).ceil()
                    });
                    tree.node_viewport_rect_with_outset(
                        id,
                        layout_scroll.0,
                        layout_scroll.1,
                        None,
                        [pad; 4],
                    )
                });
            let Some(r) = rect else {
                continue;
            };
            if r.width <= 0. || r.height <= 0. {
                continue;
            }
            let tile = Rect {
                x: (r.x * z).floor(),
                y: (r.y * z).floor(),
                width: (r.right() * z).ceil() - (r.x * z).floor(),
                height: (r.bottom() * z).ceil() - (r.y * z).floor(),
            };
            if tile.width * tile.height > MAX_AREA || video.is_some_and(|v| Self::overlaps(v, tile))
            {
                continue;
            }
            part.targets.insert(id);
            part.ancestors.extend(js.doc.ancestors(id));
            Self::include(&mut regions, tile);
        }
        if regions.is_empty()
            || regions.len() > 8
            || regions.iter().map(|r| r.width * r.height).sum::<f32>() > MAX_AREA
            || video.is_some_and(|v| regions.iter().any(|&r| Self::overlaps(v, r)))
        {
            return None;
        }
        // A normal loader moves with the document. Reject its foreground
        // candidate before copying the DOM fragment and viewport pixels.
        let scroll = (tab.scroll_x, tab.scroll_y);
        if foreground && !tree.independent_root_plane(scroll, z, &part.targets) {
            return None;
        }
        let root = part.branch(&js.doc, tree.root(), part.doc.root(), false)?;
        if part.targets.iter().any(|id| !part.remap.contains_key(id)) {
            return None;
        }
        if !foreground
            && !tree.motion_regions_fit_in(
                Some(&js.doc),
                scroll,
                z,
                &regions,
                &part.targets,
                |id| part.remap.contains_key(&id),
            )
        {
            return None;
        }
        part.remap
            .retain(|original, _| part.targets.contains(original));
        let targets = part.remap.values().copied().collect();
        let mut painter = Painter::new(frame.w, frame.h);
        painter.pixels.copy_from_slice(frame.pixels_slice());
        let animation_time_ms = js.now_ms();
        let captured_at = Instant::now();
        Some(Self {
            motion: tracks.take()??,
            tree: tree.paint_fragment(root),
            doc: part.doc,
            styles: part.styles,
            remap: part.remap,
            targets,
            scroll,
            zoom: z,
            animation_origin_ms: animation_time_ms,
            animation_time_ms,
            captured_at,
            regions,
            painter,
            foreground,
        })
    }

    fn paint(&mut self, fonts: &mut FontSystem) {
        let viewport_rect = Rect {
            x: 0.,
            y: 0.,
            width: self.painter.width as f32,
            height: self.painter.height as f32,
        };
        ferrum_layout::paint_plane(
            None,
            &mut self.painter,
            fonts,
            PaintWebpageParams {
                doc: &self.doc,
                layout: &self.tree,
                styles: &self.styles,
                images: &HashMap::new(),
                frame_surfaces: None,
                svg_cache: &mut HashMap::new(),
                viewport_rect,
                scroll_x: self.scroll.0,
                scroll_y: self.scroll.1,
                zoom: self.zoom,
                animation_time_ms: self.animation_time_ms,
                focused_node: None,
                caret_visible: false,
                caret_rect: None,
                search_matches: &[],
                active_match_idx: None,
                selection_rects: &[],
                inspected_node: None,
                elem_scroll_y: None,
            },
            &self.regions,
            self.foreground.then_some(true),
        );
    }

    // A local replay must match the committed pixels before we can animate
    // them. This excludes overlaps with frames, custom fonts and UI overlays
    // the independent painter cannot reproduce.
    fn validate(&mut self, fonts: &mut FontSystem) -> bool {
        self.validate_on(fonts, None)
    }

    fn validate_on(&mut self, fonts: &mut FontSystem, base: Option<&[u32]>) -> bool {
        let w = self.painter.width as usize;
        let h = self.painter.height as usize;
        let spans: Vec<_> = self
            .regions
            .iter()
            .flat_map(|r| {
                (r.y as usize..(r.bottom() as usize).min(h))
                    .map(move |y| y * w + r.x as usize..y * w + (r.right() as usize).min(w))
            })
            .collect();
        let before: Vec<_> = spans
            .iter()
            .flat_map(|s| self.painter.pixels[s.clone()].iter().copied())
            .collect();
        if let Some(pixels) = base {
            self.painter.pixels.copy_from_slice(pixels);
        }
        self.paint(fonts);
        // An antialiased edge can round differently when the same layer is
        // rasterized into a smaller clip. Allow one RGB level on sparse edge
        // pixels only. Alpha and the separate geometry check stay exact.
        let mut rounding = before.len() / 64;
        spans
            .into_iter()
            .flat_map(|s| self.painter.pixels[s].iter().copied())
            .zip(before)
            .all(|(a, b)| {
                if a == b {
                    return true;
                }
                if rounding == 0 || a >> 24 != b >> 24 {
                    return false;
                }
                rounding -= 1;
                a.to_le_bytes()
                    .iter()
                    .zip(b.to_le_bytes())
                    .all(|(x, y)| x.abs_diff(y) <= 1)
            })
    }

    fn advance(&mut self, fonts: &mut FontSystem, now: Instant) -> bool {
        let layers: HashMap<_, _> = self
            .motion
            .sample(now)
            .into_iter()
            .filter_map(|(id, st)| self.remap.get(&id).map(|&copy| (copy, st)))
            .collect();
        self.tree.update_layers(&layers);
        // A translation or scale may leave the validated backing region.
        // Only the document renderer can repaint content outside it.
        if !self.tree.motion_regions_fit(
            self.scroll,
            self.zoom,
            &self.regions,
            &self.targets,
            |_| true,
        ) {
            return false;
        }
        self.styles.extend(layers);
        self.animation_time_ms = self.animation_origin_ms
            + now.saturating_duration_since(self.captured_at).as_secs_f64() * 1000.0;
        self.paint(fonts);
        true
    }
}

enum Content {
    Animation(Scene),
    Scroll(scroll::Scroll),
    Pan(pan::Pan),
}

impl Content {
    fn capture(
        tab: &mut Tab,
        frame: &Frame,
        video: Option<Rect>,
        caret: bool,
        recent: bool,
        wheel: Option<(Rect, f32, f32)>,
    ) -> Option<Self> {
        let mut tracks = Tracks::new();
        if video.is_none()
            && let Some(layer) = pan::Pan::capture(tab, frame, caret, recent, wheel, &mut tracks)
        {
            return Some(Self::Pan(layer));
        }
        if let Some(scroll) = scroll::Scroll::capture(tab, frame, caret) {
            return Some(Self::Scroll(scroll));
        }
        Scene::capture_mode(tab, frame, video, false, &mut tracks).map(Self::Animation)
    }
}

struct Job {
    scene: Content,
    seq: u64,
    version: u64,
    epoch: u64,
    view: View,
    meta: Arc<Mutex<Metadata>>,
    previewed: Arc<AtomicBool>,
}

struct Metadata {
    ack: u64,
    status: Status,
    segments: (usize, u64),
}

#[derive(Default)]
pub(super) struct MotionPump {
    epoch: Arc<AtomicU64>,
    sampled: Arc<AtomicBool>,
    latest: Arc<Mutex<Option<Job>>>,
    tx: Option<SyncSender<()>>,
    scrolling: bool,
    presented: Arc<Mutex<Option<(u64, scroll::Progress)>>>,
    previewed: Arc<AtomicBool>,
    meta: Option<Arc<Mutex<Metadata>>>,
}

impl MotionPump {
    pub(super) fn has_preview(&self) -> bool {
        self.previewed.load(Ordering::Acquire)
    }

    /// Called with the packet writer held. Metadata-only updates must not
    /// stop animation, and later samples must never rewind an ack or URL.
    pub(super) fn refresh(&self, update: &Update) {
        let Some(shared) = &self.meta else { return };
        let mut meta = lock(shared);
        if let Some(status) = &update.status {
            if status.generation != meta.status.generation
                || status.scroll != meta.status.scroll
                || status.height != meta.status.height
                || status.zoom != meta.status.zoom
                || status.top_layer != meta.status.top_layer
            {
                self.epoch.fetch_add(1, Ordering::Release);
            }
            meta.status = status.clone();
        }
        meta.ack = update.ack;
        meta.segments = update.segments;
    }

    pub(super) fn take_preview(&self, link: &Link) -> bool {
        if self.tx.is_none() {
            return false;
        }
        let _writer = lock(&link.writer);
        let shown = self.previewed.swap(false, Ordering::AcqRel);
        if shown {
            self.epoch.fetch_add(1, Ordering::Release);
        }
        shown
    }
    pub(super) fn finish_scroll(&mut self, tab: &mut Tab, link: &Link, version: u64) {
        if !std::mem::take(&mut self.scrolling) {
            return;
        }
        self.epoch.fetch_add(1, Ordering::Release);
        // Only adopt a sample after a successful publication. The writer
        // serializes this handoff with the last epoch check in publish().
        let sample = {
            let _writer = lock(&link.writer);
            lock(&self.presented).take()
        };
        if let Some((v, progress)) = sample
            && v == version
        {
            progress.reconcile(tab);
        }
    }

    // A network wakeup can arrive before the next integer-pixel step.
    // Without a replacement frame or a published sample, retiring the
    // current scene would leave the following script turn without a pump.
    pub(super) fn needs_handoff(&self, tab: &Tab) -> bool {
        self.scrolling
            && (tab.needs_repaint
                || tab.needs_style_and_layout
                || !tab.has_active_smooth_scroll()
                || lock(&self.presented).is_some())
    }

    pub(super) fn pause(&self, link: &Link, next: Option<&mut Frame>) {
        self.epoch.fetch_add(1, Ordering::Release);
        if self.tx.is_some()
            && let Some(next) = next
        {
            // Synchronize with the last serial check immediately before send.
            let _writer = lock(&link.writer);
            if self.sampled.swap(false, Ordering::AcqRel) {
                next.base_seq = 0;
                next.scroll_shift = None;
                next.dirty_spans = vec![(0, next.h)];
                next.dirty_y0 = 0;
                next.dirty_y1 = next.h;
            }
        }
    }

    pub(super) fn arm(
        &mut self,
        renderer: &mut Renderer,
        frame: &Frame,
        link: &Arc<Link>,
        shm: &Arc<ShmPools>,
        version: u64,
        update: &Update,
        status: &Status,
    ) {
        let Some(view) = renderer.last else { return };
        if !view.visible || view.reduced_motion || view.w != frame.w || view.h != frame.h {
            return;
        }
        let video = renderer.video_target.map(|(_, dest, _)| dest);
        let recent = renderer
            .last_scroll_input
            .is_some_and(|t| t.elapsed() < Duration::from_secs(2));
        let wheel = renderer.last_wheel_point.filter(|_| recent);
        let Some(scene) =
            Content::capture(&mut renderer.tab, frame, video, view.caret, recent, wheel)
        else {
            return;
        };
        if self.tx.is_none() {
            let (tx, rx) = mpsc::sync_channel::<()>(1);
            let (link, shm) = (link.clone(), shm.clone());
            let pipe = renderer.pipe.clone();
            let epoch = self.epoch.clone();
            let sampled = self.sampled.clone();
            let presented = self.presented.clone();
            let latest = self.latest.clone();
            let result = thread::Builder::new()
                .name("ferrum-motion".into())
                .stack_size(8 << 20)
                .spawn(move || {
                    let mut fonts = FontSystem::new();
                    while rx.recv().is_ok() {
                        // Use the newest committed scene even if several frames
                        // arrived while a previous sample was being painted.
                        let Some(mut job) = lock(&latest).take() else {
                            continue;
                        };
                        let mut first = true;
                        let mut deadline = Instant::now() + FRAME_PERIOD;
                        for _ in 0..RESERVED {
                            thread::sleep(deadline.saturating_duration_since(Instant::now()));
                            if !job.current(&epoch, &pipe) {
                                break;
                            }
                            let now = Instant::now();
                            let advanced = match &mut job.scene {
                                Content::Animation(scene) => {
                                    (!first || scene.validate(&mut fonts))
                                        && scene.advance(&mut fonts, now)
                                }
                                Content::Scroll(scroll) => scroll.advance(now),
                                Content::Pan(pan) => {
                                    match pan.sample(&pipe, &mut fonts, now, first) {
                                        None => break,
                                        Some(false) => {
                                            first = false;
                                            deadline = Instant::now() + FRAME_PERIOD;
                                            continue;
                                        }
                                        Some(true) => true,
                                    }
                                }
                            };
                            if !advanced {
                                break;
                            }
                            first = false;
                            if !job.current(&epoch, &pipe) {
                                break;
                            }
                            job.publish(&epoch, &pipe, &link, &shm, &sampled, &presented);
                            deadline += FRAME_PERIOD;
                            if deadline <= Instant::now() {
                                deadline = Instant::now() + FRAME_PERIOD;
                            }
                        }
                    }
                });
            if result.is_err() {
                return;
            }
            self.tx = Some(tx);
        }
        let epoch = self.epoch.load(Ordering::Acquire);
        // Leave room for in-between frames. Any following renderer frame
        // must have a higher serial, even when it was produced in parallel.
        let Some(next) = renderer.next_frame_seq.checked_add(RESERVED) else {
            return;
        };
        self.scrolling = matches!(scene, Content::Scroll(_))
            || matches!(&scene, Content::Pan(pan) if pan.accepted());
        let meta = Arc::new(Mutex::new(Metadata {
            ack: update.ack,
            status: status.clone(),
            segments: update.segments,
        }));
        self.meta = Some(meta.clone());
        let job = Job {
            scene,
            seq: frame.seq,
            version,
            epoch,
            view,
            meta,
            previewed: self.previewed.clone(),
        };
        renderer.next_frame_seq = next;
        let displaced = lock(&self.latest).replace(job);
        let _ = self.tx.as_ref().unwrap().try_send(());
        drop(displaced);
    }
}

impl Drop for MotionPump {
    fn drop(&mut self) {
        self.epoch.fetch_add(1, Ordering::Release);
    }
}

impl Job {
    fn current(&self, epoch: &AtomicU64, pipe: &Pipe) -> bool {
        if epoch.load(Ordering::Acquire) != self.epoch || pipe.interrupt.version() != self.version {
            return false;
        }
        let state = pipe.lock();
        let v = state.view;
        !state.closed
            && v.visible
            && !v.reduced_motion
            && v.dark == self.view.dark
            && v.w == self.view.w
            && v.h == self.view.h
            && v.gpu_video == self.view.gpu_video
    }

    fn publish(
        &mut self,
        epoch: &AtomicU64,
        pipe: &Pipe,
        link: &Link,
        shm: &ShmPools,
        sampled: &AtomicBool,
        presented: &Mutex<Option<(u64, scroll::Progress)>>,
    ) {
        let preview = matches!(&self.scene, Content::Pan(pan) if pan.previewing());
        let scroll_y = match &self.scene {
            Content::Pan(pan) => Some(pan.y()),
            Content::Scroll(scroll) => Some(scroll.progress().y),
            _ => None,
        };
        let (painter, video_shift_y, progress) = match &mut self.scene {
            Content::Animation(scene) => (&mut scene.painter, 0, None),
            Content::Pan(pan) => {
                let progress = pan.progress();
                (&mut pan.painter, 0, progress)
            }
            Content::Scroll(scroll) => {
                let progress = scroll.progress();
                let shift = scroll.video_shift();
                (&mut scroll.painter, shift, Some(progress))
            }
        };
        self.seq += 1;
        let mut frame = Frame::from_owned(
            painter.width,
            painter.height,
            std::mem::take(&mut painter.pixels),
            self.seq,
        );
        frame.video_shift_y = video_shift_y;
        let shared = shm.write_frame(&frame);
        painter.pixels = frame.into_owned_pixels().unwrap();
        let Some(shared) = shared else { return };
        let release = ShmRelease {
            kind: SHM_KIND_FRAME,
            shm_id: shared.shm_id,
            slot: shared.slot,
        };
        let writer = lock(&link.writer);
        if self.epoch != epoch.load(Ordering::Acquire)
            || self.version != pipe.interrupt.version()
            || (preview && !pipe.motion_input_pending())
        {
            drop(writer);
            shm.release(release);
            return;
        }
        let meta = lock(&self.meta);
        let mut status = meta.status.clone();
        if let Some(y) = scroll_y {
            status.scroll.1 = y;
        }
        let (update, _) = Update::from_output(
            Output {
                ack: meta.ack,
                status: Some(status),
                ..Output::default()
            },
            None,
            meta.segments,
            Some(shared),
            None,
            0,
        );
        let sent = Packet::new(UPDATE, self.version, &update).is_ok_and(|packet| {
            if self.epoch != epoch.load(Ordering::Acquire)
                || self.version != pipe.interrupt.version()
            {
                return false;
            }
            sampled.store(true, Ordering::Release);
            let sent = packet.send(&mut writer.lock()).is_ok();
            if sent && preview {
                self.previewed.store(true, Ordering::Release);
            }
            if sent && let Some(progress) = progress {
                *lock(presented) = Some((self.version, progress));
            }
            sent
        });
        drop(meta);
        drop(writer);
        if !sent {
            shm.release(release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_storage() -> BrowserStorage {
        let mut storage = BrowserStorage::in_memory();
        // These scenarios assert animations; pin the preference so the tests
        // behave the same in local and Remote Desktop sessions.
        storage.settings.reduced_motion = crate::storage::ReducedMotionPreference::Off;
        storage
    }

    fn loader_frame() -> (Tab, Frame) {
        loader_with_header("")
    }

    fn loader_with_header(extra: &str) -> (Tab, Frame) {
        let mut storage = test_storage();
        let url = Url::parse("about:blank").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 1516., 850.);
        tab.install_html_document(
            url,
            r#"<!doctype html><style>
              body { margin:0; background:white; height:3500px }
              #moving { position:absolute; left:390px; top:590px; width:32px; height:32px;
                        background:black; animation: spin 20s linear infinite }
              @keyframes spin { 0%,20% {transform: rotate(0deg)} to {transform:rotate(360deg)} }
            </style><body><div id=moving></div>"#
                .to_owned()
                + extra,
            None,
            None,
            &mut storage,
        );
        let mut painter = Painter::new(1516, 850);
        let mut fonts = FontSystem::new();
        tab.set_smooth_wheel_enabled(true);
        tab.tick(&mut storage);
        tab.paint(
            &mut painter,
            &mut fonts,
            Rect {
                x: 0.,
                y: 0.,
                width: 1516.,
                height: 850.,
            },
            false,
        );
        (tab, Frame::from_owned(1516, 850, painter.pixels, 3))
    }

    #[test]
    fn a_flow_animation_moves_with_queued_input_below_a_static_header() {
        let (mut tab, frame) = loader_with_header(
            "<header style='position:fixed;top:0;left:0;width:100%;height:56px;background:red;z-index:12' onwheel='return false'></header>",
        );
        let vp = Rect {
            x: 0.,
            y: 0.,
            width: 1516.,
            height: 850.,
        };
        let point = (vp, 320., 400.);
        let Some(Content::Pan(mut pan)) =
            Content::capture(&mut tab, &frame, None, false, true, Some(point))
        else {
            panic!("expected independent document and header")
        };
        let pipe = Pipe::new(View {
            w: frame.w,
            h: frame.h,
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
        let mut fonts = FontSystem::new();
        let t = Instant::now();
        assert_eq!(pan.sample(&pipe, &mut fonts, t, true), Some(true));
        let src = 590 * 1516 + 390;
        let dst = 490 * 1516 + 390;
        let corner = frame.pixels_slice()[src];
        let white = frame.pixels_slice()[dst];
        assert_ne!(corner, white);
        pipe.lock().enqueue(Input::Wheel(
            vp,
            point.1,
            point.2,
            0.,
            100.,
            Modifiers::default(),
        ));
        pipe.interrupt.request_yield();
        assert_eq!(
            pan.sample(&pipe, &mut fonts, t + Duration::from_millis(30), false),
            Some(true)
        );
        assert_eq!(pan.painter.pixels[dst], corner);
        assert_eq!(pan.painter.pixels[src], white);
        assert_eq!(
            pan.sample(&pipe, &mut fonts, t + Duration::from_secs(6), false),
            Some(true)
        );
        assert_eq!(pan.painter.pixels[dst], white);
        assert_eq!(pan.painter.pixels[dst + 16 * 1516 + 16], corner);
        assert_eq!(
            &pan.painter.pixels[..1516 * 56],
            &frame.pixels_slice()[..1516 * 56]
        );
        assert_eq!(tab.scroll_y, 0.);
        assert_eq!(pipe.lock().input.len(), 1);
    }

    #[test]
    fn fractional_edge_keeps_a_rotating_indicator_after_a_wheel_reversal() {
        let mut storage = test_storage();
        let url = Url::parse("about:blank").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 400., 400.);
        let html = r#"<!doctype html><style>
            body{margin:0;background:white}
            main{height:1000px;background:#eaf1f9}
            #spin{position:absolute;left:50px;top:1029px;width:36px;height:36px;border-radius:50%;border:5px solid transparent;border-top-color:#222;animation:spin 20s linear infinite}
            @keyframes spin{from{transform:rotate(0deg)}to{transform:rotate(360deg)}}
            </style><header onwheel="return false" style="position:fixed;z-index:15;top:0;left:0;right:0;height:56px;background:rgba(220,225,230,0.96)"></header>
            <div id=spin></div><main></main><div style="height:322.5px"></div>"#;
        tab.install_html_document(url, html.to_owned(), None, None, &mut storage);
        tab.set_smooth_wheel_enabled(true);
        let mut fonts = FontSystem::new();
        tab.tick(&mut storage);
        tab.ensure_layout(&mut fonts);
        tab.scroll_by(0., 2000.);
        let vp = Rect {
            x: 0.,
            y: 0.,
            width: 400.,
            height: 400.,
        };
        let mut painter = Painter::new(400, 400);
        tab.paint(&mut painter, &mut fonts, vp, false);
        let frame = Frame::from_owned(400, 400, painter.pixels, 2);
        let point = (vp, 150., 310.);
        assert!(
            tab.js.as_ref().unwrap().compositor_animations().is_some(),
            "track"
        );
        assert!(Scene::capture(&tab, &frame, None).is_some(), "scene");
        let Some(Content::Pan(mut pan)) =
            Content::capture(&mut tab, &frame, None, false, true, Some(point))
        else {
            panic!("pan")
        };
        let pipe = Pipe::new(View {
            w: 400,
            h: 400,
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
        pipe.lock().enqueue(Input::Wheel(
            vp,
            point.1,
            point.2,
            0.,
            -100.,
            Modifiers::default(),
        ));
        pipe.interrupt.request_yield();
        let now = Instant::now();
        assert_eq!(pan.sample(&pipe, &mut fonts, now, true), Some(true));
        assert_eq!(pan.y(), tab.scroll_y - 100.);
        let before = pan.painter.pixels.clone();
        for i in 1..=16 {
            assert_eq!(
                pan.sample(
                    &pipe,
                    &mut fonts,
                    now + Duration::from_millis(500 * i),
                    false
                ),
                Some(true)
            );
        }
        assert_ne!(
            before
                .iter()
                .zip(&pan.painter.pixels)
                .filter(|(a, b)| a != b)
                .count(),
            0
        );
    }

    #[test]
    fn idle_service_keeps_unpublished_motion_until_progress_or_repaint() {
        let (mut tab, _) = loader_frame();
        let vp = Rect {
            x: 0.,
            y: 0.,
            width: 1516.,
            height: 850.,
        };
        tab.scroll_at(vp, 200., 180., 0., 150.);
        assert!(tab.has_active_smooth_scroll());
        let mut pump = MotionPump::default();
        pump.scrolling = true;
        tab.needs_repaint = false;
        assert!(!pump.needs_handoff(&tab));
        *lock(&pump.presented) = Some((
            1,
            scroll::Progress {
                y: tab.scroll_y + 5.,
                target: 150.,
                sample_time: Instant::now(),
            },
        ));
        assert!(pump.needs_handoff(&tab));
        lock(&pump.presented).take();
        tab.needs_repaint = true;
        assert!(pump.needs_handoff(&tab));
        tab.needs_repaint = false;
        tab.smooth_scroll.cancel();
        assert!(pump.needs_handoff(&tab));
    }

    #[test]
    fn document_loader_survives_rejected_foreground() {
        let (mut tab, frame) = loader_frame();
        assert!(tab.max_scroll_y() > 0.);
        let Some(Content::Animation(mut scene)) =
            Content::capture(&mut tab, &frame, None, false, true, None)
        else {
            panic!("expected the ordinary animation layer")
        };
        assert!(scene.validate(&mut FontSystem::new()));
    }

    #[test]
    #[ignore = "manual timing of the scene selection path"]
    fn document_loader_capture_latency() {
        let (mut tab, frame) = loader_frame();
        let mut samples = Vec::new();
        for i in 0..11 {
            let start = Instant::now();
            for _ in 0..50 {
                let layer = Content::capture(&mut tab, &frame, None, false, true, None);
                assert!(matches!(
                    std::hint::black_box(layer),
                    Some(Content::Animation(_))
                ));
            }
            if i >= 2 {
                samples.push(start.elapsed().as_micros() / 50);
            }
        }
        samples.sort_unstable();
        println!(
            "loader capture median_us={} samples={samples:?}",
            samples[4]
        );
    }

    fn capture_boxes(markup: &str, extra_style: &str) -> Option<Scene> {
        let mut storage = test_storage();
        let url = Url::parse("about:blank").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 400., 240.);
        tab.install_html_document(
            url,
            format!(r#"<!doctype html><style>
              body {{ margin:0; background:white }}
              #moving, #under {{ position:absolute; left:90px; top:90px; width:32px; height:32px }}
              #under {{ background:red }}
              #moving {{ background:black; animation: spin 20s linear infinite }}
              @keyframes spin {{ 0%,20% {{transform: rotate(0deg)}} to {{transform:rotate(360deg)}} }}
              {extra_style}
            </style>{markup}"#),
            None, None, &mut storage,
        );
        let mut painter = Painter::new(400, 240);
        let mut fonts = FontSystem::new();
        tab.tick(&mut storage);
        tab.paint(
            &mut painter,
            &mut fonts,
            Rect {
                x: 0.,
                y: 0.,
                width: 400.,
                height: 240.,
            },
            false,
        );
        Scene::capture(&tab, &Frame::from_owned(400, 240, painter.pixels, 3), None)
    }

    #[test]
    fn opaque_box_cannot_hide_missing_backdrop_from_validation() {
        let boxes = "<div id=under></div><div id=moving></div>";
        assert!(capture_boxes(boxes, "").is_none());
        assert!(capture_boxes(boxes, "#under { background: transparent }").is_some());
        assert!(
            capture_boxes(
                boxes,
                "#under { background: transparent; border: 1px solid black }"
            )
            .is_none()
        );
        assert!(
            capture_boxes(
                "<img id=under><div id=moving></div>",
                "#under { background: transparent }"
            )
            .is_none()
        );
        assert!(capture_boxes(boxes, "#under {left:190px}").is_some());
        assert!(capture_boxes(boxes, "#under {height:0}").is_some());
    }

    #[test]
    fn overflowing_children_must_fit_at_capture_and_on_every_sample() {
        let boxes =
            "<div id=moving><div style='width:16px;height:16px;background:red'></div></div>";
        assert!(capture_boxes(boxes, "#moving div {position:absolute;left:50px}").is_none());
        let mut scene = capture_boxes(boxes, "#moving div {position:absolute;left:26px;top:26px}")
            .expect("child still inside the reserved region at zero degrees");
        let mut fonts = FontSystem::new();
        assert!(scene.validate(&mut fonts));
        // At 45 degrees the child's far corner crosses the reserved area.
        assert!(!scene.advance(&mut fonts, Instant::now() + Duration::from_secs(6)));
    }

    fn find_layout_node<'a>(
        node: &'a ferrum_layout::LayoutNode,
        id: ferrum_html::NodeId,
    ) -> Option<&'a ferrum_layout::LayoutNode> {
        if node.dom_node == Some(id) {
            return Some(node);
        }
        node.children().iter().find_map(|child| find_layout_node(child, id))
    }

    fn spinner_with_neighbor(angle: u32, left: u32, top: u32) -> (Tab, Frame) {
        let mut storage = test_storage();
        let url = Url::parse("about:blank").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 400., 240.);
        tab.install_html_document(
            url,
            format!(
                r#"<!doctype html><style>
                  body {{ margin:0; background:white }}
                  .spinner {{ position:absolute; left:50px; top:50px; width:36px; height:36px;
                      border-radius:50%; border:5px solid transparent; border-top-color:#222;
                      animation: spin 900ms linear infinite }}
                  @keyframes spin {{
                      from {{ transform:rotate({angle}deg) }}
                      to {{ transform:rotate({angle}deg) }}
                  }}
                </style><div class="spinner" id="spinner"></div>
                <button id="neighbor" style="position:absolute;left:{left}px;top:{top}px;width:80px;height:40px">Run</button>"#
            ),
            None,
            None,
            &mut storage,
        );
        let mut painter = Painter::new(400, 240);
        let mut fonts = FontSystem::new();
        let vp = Rect {
            x: 0.,
            y: 0.,
            width: 400.,
            height: 240.,
        };
        tab.tick(&mut storage);
        tab.paint(&mut painter, &mut fonts, vp, false);
        (tab, Frame::from_owned(400, 240, painter.pixels, 3))
    }

    #[test]
    fn rounded_rotating_spinner_fits_beside_neighbor_at_fixed_angles() {
        for angle in [0u32, 45, 90] {
            let (tab, frame) = spinner_with_neighbor(angle, 120, 100);
            let doc = tab.doc().expect("document");
            let spinner_id = doc.get_element_by_id("spinner").expect("spinner");
            let button_id = doc.get_element_by_id("neighbor").expect("neighbor");
            let tree = tab.layout.as_ref().expect("layout");
            let spinner = find_layout_node(tree.root(), spinner_id).expect("spinner layout");
            let button = find_layout_node(tree.root(), button_id).expect("neighbor layout");
            let sb = spinner.dims.border_box();
            assert!(
                (sb.x - 50.).abs() < 1e-4
                    && (sb.y - 50.).abs() < 1e-4
                    && (sb.width - 46.).abs() < 1e-4
                    && (sb.height - 46.).abs() < 1e-4,
                "spinner border box: {sb:?}"
            );
            let bb = button.dims.border_box();
            assert!(
                (bb.x - 120.).abs() < 1e-4
                    && (bb.y - 100.).abs() < 1e-4
                    && (bb.width - 80.).abs() < 1e-4
                    && (bb.height - 40.).abs() < 1e-4,
                "neighbor border box: {bb:?}"
            );
            assert_eq!(
                spinner.style.resolved_border_radius(46., 46.),
                [23.0_f32; 4]
            );
            let m = spinner.style.transforms.resolve(46., 46.);
            let (sin, cos) = (angle as f32).to_radians().sin_cos();
            assert!(
                (m.a - cos).abs() < 1e-3
                    && (m.b - sin).abs() < 1e-3
                    && (m.c + sin).abs() < 1e-3
                    && (m.d - cos).abs() < 1e-3,
                "expected fixed {angle} deg rotation, got {m:?}"
            );
            let rotated = tree
                .node_border_box_in_viewport(spinner_id, 0., 0., None)
                .expect("rotated spinner box");
            let extent = 46. * (sin.abs() + cos.abs());
            assert!(
                (rotated.width - extent).abs() < 1e-3
                    && (rotated.height - extent).abs() < 1e-3,
                "spinner placement at {angle} deg: {rotated:?}"
            );
            let Some(scene) = Scene::capture(&tab, &frame, None) else {
                panic!("rounded spinner capture rejected at {angle} deg with neighbor at 120,100");
            };
            assert_eq!(
                scene.regions.len(),
                1,
                "regions at {angle} deg: {:?}",
                scene.regions
            );
            let region = scene.regions[0];
            // The inscribed circle spans 50..96 on both axes at every angle.
            // With the 10 px rotation pad and 4 px AA pad it can reach 110,
            // still clear of the neighbor button starting at x=120.
            assert!(
                region.x <= 50.
                    && region.y <= 50.
                    && region.right() >= 96.
                    && region.bottom() >= 96.,
                "region must cover the spinner at {angle} deg: {region:?}"
            );
            assert!(
                region.right() <= 110. && region.bottom() <= 110.,
                "rotated circle must stay clear of the neighbor at {angle} deg: {region:?}"
            );
        }
        for angle in [0u32, 45, 90] {
            let (tab, frame) = spinner_with_neighbor(angle, 80, 80);
            assert!(
                Scene::capture(&tab, &frame, None).is_none(),
                "a neighbor truly overlapping the spinner must reject capture at {angle} deg"
            );
        }
    }

    #[test]
    fn temporarily_transparent_rotating_layer_reappears_without_js() {
        let mut storage = test_storage();
        let url = Url::parse("about:blank").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 400., 240.);
        tab.install_html_document(url, r#"<!doctype html>
          <style>
            body { margin:0; background:white }
            #layer { position:absolute; left:90px; top:90px; width:32px; height:32px;
                     background:black; animation: fade 10s linear infinite, turn 10s linear infinite }
            @keyframes fade { 0%,40% { opacity:0 } 50%,100% { opacity:1 } }
            @keyframes turn { from { transform: rotate(0deg) } to { transform: rotate(360deg) } }
          </style><div id=layer></div>"#.into(), None, None, &mut storage);
        let mut painter = Painter::new(400, 240);
        let mut fonts = FontSystem::new();
        let rect = Rect {
            x: 0.,
            y: 0.,
            width: 400.,
            height: 240.,
        };
        for _ in 0..2 {
            tab.tick(&mut storage);
            tab.paint(&mut painter, &mut fonts, rect, false);
        }
        let frame = Frame::from_owned(400, 240, painter.pixels, 4);
        let mut scene = Scene::capture(&tab, &frame, None).expect("opacity track");
        assert!(scene.validate(&mut fonts));
        assert_eq!(scene.painter.pixels[106 * 400 + 106] & 255, 255);
        assert!(scene.advance(&mut fonts, Instant::now() + Duration::from_secs(6)));
        assert_eq!(scene.painter.pixels[106 * 400 + 106] & 255, 0);
    }

    #[test]
    fn committed_transform_is_paintable_without_the_runtime() {
        let mut storage = test_storage();
        let url = Url::parse("about:blank").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 800., 480.);
        tab.install_html_document(
            url,
            r#"<!doctype html><title>ready</title>
            <style>
                body { margin:0; background:white }
                body::before { content:""; position:absolute; top:0; left:0;
                    width:100%; height:10px; background:blue }
                #spinner { position:absolute; left:50px; top:50px; width:36px; height:36px;
                    border-radius:50%; border:5px solid transparent; border-top-color:#222;
                    animation:spin 900ms linear infinite }
                @keyframes spin { from {transform:rotate(0deg)} to {transform:rotate(360deg)} }
            </style><div id=spinner></div>"#
                .into(),
            None,
            None,
            &mut storage,
        );
        let mut painter = Painter::new(800, 480);
        let mut fonts = FontSystem::new();
        let rect = Rect {
            x: 0.,
            y: 0.,
            width: 800.,
            height: 480.,
        };
        tab.tick(&mut storage);
        tab.paint(&mut painter, &mut fonts, rect, false);
        let frame = Frame::from_owned(800, 480, painter.pixels, 3);
        assert!(tab.js.as_ref().unwrap().compositor_animations().is_some());
        let mut scene = Scene::capture(&tab, &frame, None).expect("visible loader");
        drop(tab);
        assert!(scene.validate(&mut fonts));
        assert!(scene.advance(&mut fonts, Instant::now() + Duration::from_millis(220)));
        assert!(scene.painter.pixels != frame.pixels_slice());
        assert_eq!(&scene.painter.pixels[..8000], &frame.pixels_slice()[..8000]);
    }

    #[test]
    fn indeterminate_progress_advances_during_compositor_replay() {
        let mut storage = test_storage();
        let url = Url::parse("about:blank").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 400., 240.);
        tab.install_html_document(
            url,
            r#"<!doctype html><style>
                body { margin:0; background:white }
                #p { position:absolute; left:20px; top:20px; width:200px; height:20px;
                     animation: fade 10s linear infinite }
                @keyframes fade { from { opacity:1 } to { opacity:0.99 } }
            </style><progress id="p"></progress>"#
                .into(),
            None,
            None,
            &mut storage,
        );
        let mut painter = Painter::new(400, 240);
        let mut fonts = FontSystem::new();
        let rect = Rect {
            x: 0.,
            y: 0.,
            width: 400.,
            height: 240.,
        };
        let px = |pixels: &[u32], x: usize, y: usize| -> (u8, u8, u8) {
            let v = pixels[y * 400 + x] & 0xffffff;
            (((v >> 16) & 0xff) as u8, ((v >> 8) & 0xff) as u8, (v & 0xff) as u8)
        };
        tab.js.as_mut().unwrap().start_instant = Instant::now();
        tab.tick(&mut storage);
        tab.paint(&mut painter, &mut fonts, rect, false);
        let frame = Frame::from_owned(400, 240, painter.pixels, 2);
        let mut scene = Scene::capture(&tab, &frame, None).expect("progress scene");
        drop(tab);
        assert!(scene.validate(&mut fonts));
        let left0 = px(&scene.painter.pixels, 45, 30);
        let mid0 = px(&scene.painter.pixels, 120, 30);
        assert!(
            left0.0.abs_diff(0) <= 2 && left0.1.abs_diff(117) <= 2 && left0.2.abs_diff(255) <= 2,
            "left capsule at t=0: {left0:?}"
        );
        assert_eq!(mid0, (239, 239, 239));
        assert!(scene.advance(&mut fonts, Instant::now() + Duration::from_millis(500)));
        assert_eq!(px(&scene.painter.pixels, 45, 30), (239, 239, 239));
        let mid1 = px(&scene.painter.pixels, 120, 30);
        assert!(
            mid1.0 < 20 && mid1.1.abs_diff(117) <= 2 && mid1.2 > 200,
            "center capsule at t=500ms: {mid1:?}"
        );
    }
}
