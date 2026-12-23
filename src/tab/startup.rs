//! Order subresource work around the first page paint. No waits on the UI
//! thread. The document worker opens the media lane on a subsequent turn.
use super::*;
use std::time::{Duration, Instant};

type Download = (u64, Instant, HttpRequest, NetResourceKind);
pub(super) const MAX_DOWNLOADS: usize = 28;
const MAX_IMAGES: usize = MAX_DOWNLOADS - 4;
// An empty script-driven document may itself be waiting for an image or
// media promise. Never make loading depend on a successful window.load.
const EMPTY_PAGE_LIMIT: Duration = Duration::from_secs(2);

#[derive(Default)]
enum Phase {
    #[default]
    Open,
    AwaitPaint,
    AwaitContent(Instant),
    Painted,
}

#[derive(Default)]
pub(super) struct Downloads {
    document: VecDeque<Download>,
    images: VecDeque<Download>,
    active_images: usize,
    pub(super) has_frame_loop: bool,
    phase: Phase,
}

impl Downloads {
    pub(super) fn clear(&mut self) {
        self.document.clear();
        self.images.clear();
        self.active_images = 0;
        self.phase = Phase::Open;
    }

    pub(super) fn begin(&mut self, visible: bool) {
        self.phase = if self.has_frame_loop && visible {
            Phase::AwaitPaint
        } else {
            Phase::Open
        };
    }

    pub(super) fn holding(&self) -> bool {
        !matches!(self.phase, Phase::Open)
    }

    pub(super) fn enqueue(&mut self, job: Download) {
        if job.3.is_media_asset() {
            self.images.push_back(job);
        } else {
            self.document.push_back(job);
        }
    }

    pub(super) fn next(&mut self) -> Option<Download> {
        if let Some(job) = self.document.pop_front() {
            return Some(job);
        }
        if self.holding() || self.active_images >= MAX_IMAGES {
            return None;
        }
        let job = self.images.pop_front()?;
        self.active_images += 1;
        Some(job)
    }

    pub(super) fn finished(&mut self, kind: &NetResourceKind) {
        if kind.is_media_asset() {
            self.active_images = self.active_images.saturating_sub(1);
        }
    }

    fn painted(&mut self, content: bool, now: Instant) {
        if content {
            self.phase = Phase::Painted;
        } else if matches!(self.phase, Phase::AwaitPaint) {
            self.phase = Phase::AwaitContent(now);
        }
    }

    fn release(&mut self, visible: bool, now: Instant) -> bool {
        let ready = match self.phase {
            Phase::Open => return false,
            Phase::AwaitPaint => false,
            Phase::AwaitContent(first) => now.saturating_duration_since(first) >= EMPTY_PAGE_LIMIT,
            Phase::Painted => true,
        };
        if !visible || ready {
            self.phase = Phase::Open;
            return true;
        }
        false
    }
}

impl Tab {
    pub(super) fn note_page_paint(&mut self) {
        if !self.queue.holding() || self.needs_style_and_layout {
            return;
        }
        let Some(tree) = self.layout.as_ref() else {
            return;
        };
        // On a scripted page the first frame can be an empty skeleton.
        // Text can already be useful while a deferred script is outstanding.
        // An image-only page can proceed as soon as parsing has settled.
        let ready = self.dom_load_events_fired
            || !self.js_enabled
            || self.pending_css_requests == 0 && has_visible_text(tree, self.scroll_y / self.zoom);
        self.queue.painted(ready, Instant::now());
        self.deferred_tick_work = true;
    }

    pub(super) fn start_painted_media(&mut self) {
        if self.queue.release(self.page_visible, Instant::now()) {
            if let Some(js) = &mut self.js {
                js.defer_media_start(false);
            }
            self.pump_network();
            self.release_initial_images();
        }
    }
}

fn has_visible_text(tree: &LayoutTree, scroll_y: f32) -> bool {
    let mut nodes = vec![tree.root()];
    while let Some(node) = nodes.pop() {
        if node.style.opacity <= 0. {
            continue;
        }
        let top = if node.is_fixed { 0. } else { scroll_y };
        if node.text_runs.iter().any(|run| {
            !run.style.visibility_hidden
                && run.style.opacity > 0.
                && run.rect.bottom() > top
                && run.rect.y < top + tree.viewport_height
                && run.rect.right() > 0.
                && run.rect.x < tree.viewport_width
                && !run.text.trim().is_empty()
        }) {
            return true;
        }
        nodes.extend(node.children().iter().rev());
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(id: u64, kind: NetResourceKind) -> Download {
        (
            id,
            Instant::now(),
            HttpRequest::get(Url::parse("https://example.test/").unwrap()),
            kind,
        )
    }

    #[test]
    fn image_backlog_never_occupies_the_last_document_slots() {
        let mut q = Downloads {
            has_frame_loop: true,
            ..Default::default()
        };
        q.begin(true);
        for id in 0..MAX_DOWNLOADS {
            q.enqueue(request(
                id as u64,
                NetResourceKind::Image {
                    raw_src: id.to_string(),
                },
            ));
        }
        assert!(q.next().is_none());
        q.enqueue(request(
            100,
            NetResourceKind::Stylesheet {
                order_idx: 0,
                link_nid: None,
                owner: (NodeId(1), "style.css".into()),
            },
        ));
        assert_eq!(q.next().unwrap().0, 100);
        let now = Instant::now();
        q.painted(true, now);
        assert!(q.next().is_none(), "the drawing turn still owns the frame");
        assert!(q.release(true, now));
        for n in 0..MAX_IMAGES {
            assert_eq!(q.next().unwrap().0, n as u64);
        }
        assert!(q.next().is_none());
        q.enqueue(request(
            101,
            NetResourceKind::ExternalScript {
                order_id: Some(1),
                script_nid: NodeId(2),
                parser_inserted: true,
            },
        ));
        assert_eq!(q.next().unwrap().0, 101);
        q.finished(&NetResourceKind::Image {
            raw_src: "0".into(),
        });
        assert_eq!(q.next().unwrap().0, MAX_IMAGES as u64);
        q.clear();
        q.begin(true);
        assert!(q.holding() && q.images.is_empty() && q.active_images == 0);
    }

    #[test]
    fn blank_frame_does_not_deadlock_media_dependent_or_hidden_documents() {
        let mut q = Downloads {
            has_frame_loop: true,
            ..Default::default()
        };
        let t = Instant::now();
        q.begin(true);
        assert!(!q.release(true, t + EMPTY_PAGE_LIMIT));
        q.painted(false, t);
        assert!(!q.release(true, t));
        q.painted(false, t + Duration::from_millis(1));
        assert!(q.release(true, t + EMPTY_PAGE_LIMIT));
        q.begin(true);
        assert!(q.release(false, t));
        q.begin(false);
        assert!(!q.holding());
        let mut embedder = Downloads::default();
        embedder.begin(true);
        assert!(!embedder.holding());
    }

    fn pending_tab() -> (Tab, BrowserStorage) {
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("about:blank").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 480., 240.);
        tab.queue.has_frame_loop = true;
        let mut image = RgbaImage::new(4, 4);
        for p in image.data.chunks_exact_mut(4) {
            p.copy_from_slice(&[255, 0, 0, 255]);
        }
        let data = ferrum_net::base64::encode(&image.encode_png());
        tab.install_html_document(
            url,
            format!(
                r#"<!doctype html><style>body{{margin:0}}
           nav{{height:40px;background:#123456}}</style><nav>Menu</nav>
           <img width="64" height="48" src="data:image/png;base64,{data}">
           <video id="player" muted preload="auto" src="data:video/mp4;base64,AA=="></video>
           <script>window.addEventListener('load',()=>document.title='loaded')</script>"#
            ),
            None,
            None,
            &mut storage,
        );
        (tab, storage)
    }

    fn selected(tab: &mut Tab) -> bool {
        let rt = tab.js.as_mut().unwrap();
        let v = rt
            .eval_script("document.getElementById('player').currentSrc")
            .unwrap();
        !rt.val_to_string(&v).is_empty()
    }

    #[test]
    fn document_paints_before_image_decode_and_video_selection() {
        let (mut tab, mut storage) = pending_tab();
        tab.tick(&mut storage);
        let mut fonts = FontSystem::new();
        tab.ensure_layout(&mut fonts);
        assert!(tab.images.is_empty() && tab.is_loading());
        assert!(!selected(&mut tab));
        let mut pixels = Painter::new(480, 240);
        tab.paint(
            &mut pixels,
            &mut fonts,
            Rect {
                x: 0.,
                y: 0.,
                width: 480.,
                height: 240.,
            },
            false,
        );
        assert_eq!(pixels.pixels[10 * 480 + 300], 0xff123456);
        assert!(tab.images.is_empty() && !tab.window_load_fired);
        assert!(!selected(&mut tab));
        tab.tick(&mut storage);
        assert_eq!(tab.images.len(), 1);
        assert!(selected(&mut tab));
        assert!(tab.window_load_fired);
        assert_eq!(
            tab.js.as_ref().unwrap().doc.title().as_deref(),
            Some("loaded")
        );
    }

    #[test]
    fn stop_before_first_frame_discards_postponed_media() {
        let (mut tab, mut storage) = pending_tab();
        tab.stop_loading();
        tab.tick(&mut storage);
        assert!(tab.images.is_empty() && !tab.queue.holding());
        assert!(!selected(&mut tab));
        assert!(tab.image_queue.before_paint.is_empty());
    }
}
