//! Schedule HTML images only after choosing the source for this viewport.
//! Deferred images are not part of the initial load barrier.
use super::*;
use std::collections::BTreeSet;

/// External SVG use references go through the regular image policy and
/// must stay same-origin on every hop. A raw fragment is local to the DOM.
pub(super) fn sprite_request(
    sprites: &mut ferrum_image::svg::SvgSprites,
    el: &ferrum_html::ElementData,
    base: &Url,
    origin: &Url,
    csp: Option<&ferrum_net::CspPolicy>,
) -> Option<HttpRequest> {
    let href = el.get_attr("href").or_else(|| el.get_attr("xlink:href"))?.trim();
    let path = href.split('#').next()?;
    if path.is_empty() || href.len() > 4096 {
        return None;
    }
    let mut url = base.join_subresource(path).ok()?;
    url.fragment = None;
    if !matches!(url.scheme.as_str(), "http" | "https")
        || url.includes_credentials()
        || !url.same_origin(origin)
        || csp.is_some_and(|policy| !policy.allows_url("img-src", origin, &url))
        || !sprites.register(path, &url.to_string())
    {
        return None;
    }
    let mut req = HttpRequest::subresource_get(url, origin);
    req.same_origin_only = true;
    req.resource = Some(ferrum_net::ResourcePolicy::new(ferrum_net::ResourceKind::Image, csp.cloned()));
    Some(req)
}

#[derive(Default)]
pub(super) struct ImageQueue {
    lazy: BTreeSet<NodeId>,
    pub(super) before_paint: BTreeSet<NodeId>,
    failed: HashSet<String>,
    original: HashMap<String, String>,
    aliases: HashMap<String, Vec<String>>,
    pub(super) bytes: usize,
}

struct ImageAnimTrack {
    frame_index: usize,
    frame_count: usize,
    /// Total number of plays (`0` = infinite, `1` = play once, `N` = play `N` times).
    loop_count: u32,
    plays_completed: u32,
    delays_ms: Vec<u32>,
    cycle_ms: u64,
    next_deadline: std::time::Instant,
    /// Remaining time in current frame captured when the tab is hidden or unrendered.
    paused_remaining: Option<std::time::Duration>,
    /// Whether at least one connected DOM/CSS consumer currently renders this resource.
    rendered: bool,
    /// True once a finite `loop_count` finishes on its final frame.
    finished: bool,
}

#[derive(Default)]
pub(super) struct ImageAnimations {
    tracks: HashMap<usize, ImageAnimTrack>,
}

impl ImageAnimations {
    pub(super) fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.tracks.clear();
    }

    pub(super) fn retain_present(&mut self, images: &HashMap<String, ImageResource>) {
        if self.tracks.is_empty() {
            return;
        }
        self.tracks
            .retain(|&id, _| images.values().any(|img| img.is_animated() && img.identity() == id));
    }

    /// Registers an animated `ImageResource` (no-op for static images) and returns
    /// its current frame index so URL aliases stay synchronized on the same timeline.
    /// Newly created tracks start paused (`rendered = false`) until `set_rendered_ids`
    /// confirms an active document/CSS consumer.
    pub(super) fn register(&mut self, img: &ImageResource, now: std::time::Instant) -> usize {
        if !img.is_animated() {
            return 0;
        }
        let id = img.identity();
        if let Some(track) = self.tracks.get(&id) {
            return track.frame_index;
        }
        let frame_count = img.frame_count();
        let mut delays_ms = Vec::with_capacity(frame_count);
        let mut cycle_ms = 0u64;
        for i in 0..frame_count {
            let d = img.frame_delay_ms(i).unwrap_or(100).max(1);
            delays_ms.push(d);
            cycle_ms = cycle_ms.saturating_add(d as u64);
        }
        let first_delay = std::time::Duration::from_millis(delays_ms[0] as u64);
        self.tracks.insert(
            id,
            ImageAnimTrack {
                frame_index: 0,
                frame_count,
                loop_count: img.loop_count(),
                plays_completed: 0,
                delays_ms,
                cycle_ms: cycle_ms.max(1),
                next_deadline: now + first_delay,
                paused_remaining: Some(first_delay),
                rendered: false,
                finished: false,
            },
        );
        0
    }

    pub(super) fn set_rendered_ids(
        &mut self,
        rendered_ids: &HashSet<usize>,
        now: std::time::Instant,
        visible: bool,
    ) {
        for (&id, track) in &mut self.tracks {
            let is_rendered = rendered_ids.contains(&id);
            if track.rendered == is_rendered {
                if is_rendered
                    && visible
                    && !track.finished
                    && let Some(rem) = track.paused_remaining.take()
                {
                    track.next_deadline = now + rem;
                }
                continue;
            }
            track.rendered = is_rendered;
            if track.finished {
                continue;
            }
            if is_rendered {
                if visible && let Some(rem) = track.paused_remaining.take() {
                    track.next_deadline = now + rem;
                }
            } else if track.paused_remaining.is_none() {
                track.paused_remaining = Some(track.next_deadline.saturating_duration_since(now));
            }
        }
    }

    pub(super) fn pause(&mut self, now: std::time::Instant) {
        for track in self.tracks.values_mut() {
            if !track.finished && track.rendered && track.paused_remaining.is_none() {
                track.paused_remaining = Some(track.next_deadline.saturating_duration_since(now));
            }
        }
    }

    pub(super) fn resume(&mut self, now: std::time::Instant) {
        for track in self.tracks.values_mut() {
            if !track.finished
                && track.rendered
                && let Some(rem) = track.paused_remaining.take()
            {
                track.next_deadline = now + rem;
            }
        }
    }

    pub(super) fn has_active(&self) -> bool {
        self.tracks.values().any(|t| !t.finished && t.rendered)
    }

    pub(super) fn next_deadline(&self) -> Option<std::time::Instant> {
        self.tracks
            .values()
            .filter(|t| !t.finished && t.rendered && t.paused_remaining.is_none())
            .map(|t| t.next_deadline)
            .min()
    }

    /// Advances all due rendered animated tracks at `now` and updates matching `ImageResource`
    /// instances in `images`. Script-side `js.images` keeps its cursor untouched so canvas
    /// `drawImage` / `createPattern` stay independent of display playback.
    pub(super) fn advance(
        &mut self,
        images: &mut HashMap<String, ImageResource>,
        now: std::time::Instant,
    ) -> bool {
        if self.tracks.is_empty() {
            return false;
        }
        if !self.tracks.values().any(|t| {
            !t.finished && t.rendered && t.paused_remaining.is_none() && now >= t.next_deadline
        }) {
            return false;
        }

        let mut updated: Vec<(usize, usize)> = Vec::new();
        for (&id, track) in &mut self.tracks {
            if track.finished
                || !track.rendered
                || track.paused_remaining.is_some()
                || now < track.next_deadline
            {
                continue;
            }
            let old_frame = track.frame_index;
            let overdue_ms = now
                .saturating_duration_since(track.next_deadline)
                .as_millis() as u64;
            if overdue_ms >= track.cycle_ms {
                let full_cycles = overdue_ms / track.cycle_ms;
                if track.loop_count == 0 {
                    track.next_deadline +=
                        std::time::Duration::from_millis(full_cycles.saturating_mul(track.cycle_ms));
                } else {
                    let remaining_plays =
                        track.loop_count.saturating_sub(track.plays_completed) as u64;
                    if full_cycles >= remaining_plays {
                        track.plays_completed = track.loop_count;
                        track.frame_index = track.frame_count - 1;
                        track.finished = true;
                    } else {
                        track.plays_completed =
                            track.plays_completed.saturating_add(full_cycles as u32);
                        track.next_deadline += std::time::Duration::from_millis(
                            full_cycles.saturating_mul(track.cycle_ms),
                        );
                    }
                }
            }
            while !track.finished && now >= track.next_deadline {
                if track.frame_index + 1 < track.frame_count {
                    track.frame_index += 1;
                    if track.frame_index == track.frame_count - 1
                        && track.loop_count > 0
                        && track.plays_completed.saturating_add(1) >= track.loop_count
                    {
                        track.plays_completed = track.loop_count;
                        track.finished = true;
                        break;
                    }
                } else {
                    track.plays_completed = track.plays_completed.saturating_add(1);
                    if track.loop_count > 0 && track.plays_completed >= track.loop_count {
                        track.finished = true;
                        break;
                    }
                    track.frame_index = 0;
                }
                let d = track.delays_ms[track.frame_index].max(1) as u64;
                track.next_deadline += std::time::Duration::from_millis(d);
            }
            if track.frame_index != old_frame {
                updated.push((id, track.frame_index));
            }
        }

        if updated.is_empty() {
            return false;
        }

        let mut any_applied = false;
        for img in images.values_mut() {
            if img.is_animated()
                && let Some(&(_, idx)) = updated.iter().find(|&&(id, _)| id == img.identity())
            {
                any_applied |= img.set_frame_index(idx);
            }
        }
        any_applied
    }
}

impl Tab {
    /// Cancels pending lazy/in-flight image scheduling while preserving
    /// decoded-image byte accounting for images retained in `self.images`.
    pub(super) fn stop_image_loading(&mut self) {
        self.image_queue.lazy.clear();
        for id in std::mem::take(&mut self.image_queue.before_paint) {
            if let Some(js) = &mut self.js {
                js.finish_image(id, false);
            }
        }
        self.image_queue.aliases.clear();
        let images = &self.images;
        let failed = &self.image_queue.failed;
        self.image_queue
            .original
            .retain(|_, raw| images.contains_key(raw) || failed.contains(raw));
        self.fetched_img_urls
            .retain(|raw| images.contains_key(raw) || failed.contains(raw));
    }
    pub(super) fn select_images(&mut self, mut nodes: Vec<NodeId>) {
        let Some(js) = self.js.as_mut() else { return };
        nodes.extend(js.changed_images());
        let vp = MediaViewport {
            width: self.viewport_w / self.zoom,
            height: self.viewport_h / self.zoom,
            dark_mode: self.dark_mode,
            reduced_motion: js.reduced_motion,
        };
        let mut pending = Vec::new();
        for id in nodes {
            let selected = js.select_image(id, vp, self.zoom);
            let lazy = self.js_enabled
                && js
                    .doc
                    .as_element(id)
                    .and_then(|el| el.get_attr("loading"))
                    .is_some_and(|s| s.eq_ignore_ascii_case("lazy"));
            if !js.doc.image_sources.contains_key(&id) {
                self.image_queue.lazy.remove(&id);
                self.image_queue.before_paint.remove(&id);
                continue;
            }
            if lazy && !js.image_requested_decode(id) {
                if self.image_queue.before_paint.remove(&id) || selected.is_some() {
                    self.image_queue.lazy.insert(id);
                }
            } else if selected.is_some() || self.image_queue.lazy.contains(&id) {
                self.image_queue.lazy.remove(&id);
                pending.push(id);
            }
        }
        for id in pending {
            self.start_image(id);
        }
    }

    pub(super) fn nearby_images(&mut self) {
        if self.image_queue.lazy.is_empty() {
            return;
        }
        let (Some(layout), Some(js)) = (&self.layout, &self.js) else {
            return;
        };
        let mut pending = Vec::new();
        let margin = layout.viewport_height.max(300.);
        let x = self.scroll_x / self.zoom;
        let y = self.scroll_y / self.zoom;
        for &id in &self.image_queue.lazy {
            if js.image_requested_decode(id)
                || layout.node_bounds.get(&id).is_some_and(|r| {
                    r.x < x + layout.viewport_width + margin
                        && r.right() >= x - margin
                        && r.y < y + layout.viewport_height + margin
                        && r.bottom() >= y - margin
                })
            {
                pending.push(id);
            }
        }
        for id in pending {
            self.image_queue.lazy.remove(&id);
            self.start_image(id);
        }
    }

    pub(super) fn release_initial_images(&mut self) {
        for id in std::mem::take(&mut self.image_queue.before_paint) {
            self.start_image(id);
        }
    }

    fn start_image(&mut self, id: NodeId) {
        if self.queue.holding() {
            self.image_queue.before_paint.insert(id);
            return;
        }
        let Some(js) = &mut self.js else {
            return;
        };
        let Some(selection) = js.doc.image_sources.get(&id) else {
            return;
        };
        let src = selection.key();
        if self.images.contains_key(src) {
            js.finish_image(id, true);
            return;
        }
        if self.image_queue.failed.contains(src) {
            js.finish_image(id, false);
            return;
        }
        if self.fetched_img_urls.contains(src) {
            return;
        }
        let connected = js.doc.composed_root(id) == js.doc.root();
        let owner_doc = js.doc.nodes.get(id.0).map_or(js.doc.root(), |n| n.owner_doc);
        let child_realm = (owner_doc != js.doc.root())
            .then(|| js.realm_for_doc(owner_doc))
            .flatten();
        let resolve_base = if child_realm.is_some() {
            js.node_base_url(id).clone()
        } else {
            self.resolve_base_url.clone()
        };
        let resolved = resolve_base.join_subresource(&selection.source).ok();
        if resolved.is_none() && connected && js.console.len() < 512 {
            js.console.push(ConsoleEntry {
                level: LogLevel::Warn,
                text: format!(
                    "Image URL parse failed: {}",
                    selection.source.chars().take(160).collect::<String>()
                ),
            });
        }
        let child_csp = child_realm.and_then(|r| js.realm_csp(r));
        let eff_csp = child_csp.as_ref().or(self.csp.as_ref());
        let url = resolved.filter(|u| {
            let scheme_ok = matches!(u.scheme.as_str(), "http" | "https" | "data" | "blob")
                || u.scheme == "file" && self.url.allows_navigation_to(u);
            if !scheme_ok {
                return false;
            }
            let csp_ok = eff_csp.is_none_or(|p| p.allows_url("img-src", &self.url, u));
            if !csp_ok && js.console.len() < 512 {
                js.console.push(ConsoleEntry {
                    level: LogLevel::Warn,
                    text: format!("CSP blocked img-src: {u}"),
                });
            }
            csp_ok
        });
        let Some(url) = url.filter(|_| self.fetched_img_urls.len() < 1024) else {
            js.finish_image(id, false);
            return;
        };
        let raw_src = src.to_owned();
        self.fetched_img_urls.insert(raw_src.clone());
        const ASYNC_INLINE_IMAGE_BYTES: usize = 16 * 1024;
        if url.scheme == "data" {
            let data_len = url.opaque.as_ref().map_or(raw_src.len(), String::len);
            if data_len >= ASYNC_INLINE_IMAGE_BYTES
                && let Some(waker) = self.net_waker.clone()
            {
                self.pending_requests += 1;
                let req_id = ferrum_js::next_net_request_id();
                let started_at = std::time::Instant::now();
                let generation = self.fetch_generation;
                let tx = self.tx.clone();
                let client = self.http.clone();
                let current = Arc::downgrade(&self.loading);
                let req_url = url.to_string();
                self.register_net_log_entry(
                    req_id,
                    super::NetReqState::Pending,
                    super::NetInitiatorKind::Image,
                    "GET",
                    &req_url,
                    started_at,
                );
                super::pool::TabPool::assets().spawn(move || {
                    if current.upgrade().is_none() {
                        return;
                    }
                    let result = client.send(HttpRequest::get(url));
                    let decoded = result.as_ref().ok().and_then(|resp| {
                        std::panic::catch_unwind(|| decode_image_resource(&resp.body))
                            .ok()
                            .and_then(Result::ok)
                            .map(|img| {
                                img.prewarm_mip_pyramid();
                                img
                            })
                    });
                    if current.upgrade().is_some() {
                        let _ = tx.send(NetWorkerMsg {
                            req_id,
                            started_at,
                            generation,
                            kind: NetResourceKind::Image { raw_src },
                            req_method: String::from("GET"),
                            req_url,
                            result,
                            decoded,
                            favicon: None,
                            font: None,
                            stylesheet: None,
                            parsed_script: None,
                            from_preload: true,
                            no_store: false,
                        });
                        waker();
                    }
                });
                return;
            }
            let decoded = match self.http.send(HttpRequest::get(url.clone())) {
                Ok(resp) => decode_image_resource(&resp.body).ok().map(|img| {
                    if img.width >= 256 || img.height >= 256 {
                        img.prewarm_mip_pyramid();
                    }
                    img
                }),
                Err(err) => {
                    if connected && js.console.len() < 512 {
                        js.console.push(ConsoleEntry {
                            level: LogLevel::Warn,
                            text: format!("Data image load failed: {err}"),
                        });
                    }
                    None
                }
            };
            self.decoded_image(raw_src, decoded);
            return;
        }
        if url.scheme == "blob" {
            let Some(bytes) = js.lookup_blob_bytes(&url) else {
                if connected && js.console.len() < 512 {
                    js.console.push(ConsoleEntry {
                        level: LogLevel::Warn,
                        text: format!("Blob image not found: {url}"),
                    });
                }
                self.decoded_image(raw_src, None);
                return;
            };
            if bytes.len() >= ASYNC_INLINE_IMAGE_BYTES
                && let Some(waker) = self.net_waker.clone()
            {
                self.pending_requests += 1;
                let req_id = ferrum_js::next_net_request_id();
                let started_at = std::time::Instant::now();
                let generation = self.fetch_generation;
                let tx = self.tx.clone();
                let current = Arc::downgrade(&self.loading);
                let req_url = url.to_string();
                let final_url = url.clone();
                self.register_net_log_entry(
                    req_id,
                    super::NetReqState::Pending,
                    super::NetInitiatorKind::Image,
                    "BLOB",
                    &req_url,
                    started_at,
                );
                super::pool::TabPool::assets().spawn(move || {
                    if current.upgrade().is_none() {
                        return;
                    }
                    let t0 = std::time::Instant::now();
                    let blob_len = bytes.len();
                    let decoded = std::panic::catch_unwind(|| decode_image_resource(&bytes))
                        .ok()
                        .and_then(Result::ok)
                        .map(|img| {
                            img.prewarm_mip_pyramid();
                            img
                        });
                    let resp = HttpResponse {
                        final_url,
                        version: None,
                        status: 200,
                        reason: String::from("OK"),
                        headers: Vec::new(),
                        body: Vec::new(),
                        encoded_body_size: blob_len,
                        duration_ms: t0.elapsed().as_millis() as u64,
                        timing: Default::default(),
                        from_cache: true,
                        origin_tainted: false,
                        tls_info: None,
                        csp: None,
                        nosniff: false,
                    };
                    if current.upgrade().is_some() {
                        let _ = tx.send(NetWorkerMsg {
                            req_id,
                            started_at,
                            generation,
                            kind: NetResourceKind::Image { raw_src },
                            req_method: String::from("BLOB"),
                            req_url,
                            result: Ok(resp),
                            decoded,
                            favicon: None,
                            font: None,
                            stylesheet: None,
                            parsed_script: None,
                            from_preload: true,
                            no_store: false,
                        });
                        waker();
                    }
                });
                return;
            }
            let decoded = decode_image_resource(&bytes).ok().map(|img| {
                if img.width >= 256 || img.height >= 256 {
                    img.prewarm_mip_pyramid();
                }
                img
            });
            self.decoded_image(raw_src, decoded);
            return;
        }
        // .src returns an absolute URL even when markup used a relative
        // path. Match those requests before enqueueing a second download.
        if url.scheme != "data" {
            let key = selection.absolute_key(url.to_string());
            if let Some(original) = self.image_queue.original.get(&key) {
                if let Some(image) = self.images.get(original).cloned() {
                    let animated = image.is_animated();
                    js.view.invalidate();
                    js.images.insert(raw_src.clone(), image.clone());
                    self.images_layout_revision = self.images_layout_revision.wrapping_add(1);
                    js.view.images_layout_revision = self.images_layout_revision;
                    self.images.insert(raw_src, image);
                    self.needs_style_and_layout = true;
                    self.needs_repaint = true;
                    js.finish_image(id, true);
                    if animated {
                        self.sync_rendered_image_animations(std::time::Instant::now());
                    }
                } else if self.image_queue.failed.contains(original) {
                    self.image_queue.failed.insert(raw_src);
                    js.finish_image(id, false);
                } else {
                    self.image_queue
                        .aliases
                        .entry(original.clone())
                        .or_default()
                        .push(raw_src);
                }
                return;
            }
            self.image_queue.original.insert(key, raw_src.clone());
        }
        let request = js.element_request(id, url, ferrum_net::ResourceKind::Image, false);
        self.spawn_net_task(request, NetResourceKind::Image { raw_src });
    }

    fn parent_has_definite_height(&self, js: &JsRuntime, node_id: NodeId) -> bool {
        use ferrum_css::{IntrinsicSize, LengthVal};
        let mut cur = node_id;
        for _ in 0..js.doc.nodes.len() {
            let Some(parent) = js
                .doc
                .assigned_slot(cur)
                .or(js.doc.nodes[cur.0].parent)
                .or_else(|| js.doc.shadow(cur).map(|root| root.host))
            else {
                return false;
            };
            if parent == js.doc.root() {
                return true;
            }
            let Some(pstyle) = self.styles.get(&parent) else {
                return false;
            };
            if pstyle.height_intrinsic != IntrinsicSize::None {
                return false;
            }
            match &pstyle.height {
                LengthVal::Px(_) => return true,
                LengthVal::Calc { percent, .. } if *percent == 0.0 => return true,
                LengthVal::Auto | LengthVal::None => return false,
                _ => {
                    // Percentage/calc heights are only definite if the ancestor
                    // chain resolves to a definite containing-block height.
                    cur = parent;
                }
            }
        }
        false
    }

    fn parent_has_definite_width(&self, js: &JsRuntime, node_id: NodeId) -> bool {
        use ferrum_css::{Display, FloatMode, IntrinsicSize, LengthVal, Position};
        let mut cur = node_id;
        for _ in 0..js.doc.nodes.len() {
            let Some(parent) = js
                .doc
                .assigned_slot(cur)
                .or(js.doc.nodes[cur.0].parent)
                .or_else(|| js.doc.shadow(cur).map(|root| root.host))
            else {
                return false;
            };
            if parent == js.doc.root() {
                return true;
            }
            let Some(pstyle) = self.styles.get(&parent) else {
                return false;
            };
            if pstyle.width_intrinsic != IntrinsicSize::None
                || pstyle.min_width_intrinsic != IntrinsicSize::None
                || pstyle.max_width_intrinsic != IntrinsicSize::None
            {
                return false;
            }
            match &pstyle.width {
                LengthVal::Px(_) => return true,
                LengthVal::Calc { percent, .. } if *percent == 0.0 => return true,
                LengthVal::Auto | LengthVal::None => {
                    // Only a normal-flow block container fills its parent's
                    // width without shrink-to-fit sizing.
                    if !matches!(
                        pstyle.display,
                        Display::Block
                            | Display::FlowRoot
                            | Display::ListItem
                            | Display::FlowRootListItem
                    )
                        || pstyle.float != FloatMode::None
                        || matches!(pstyle.position, Position::Absolute | Position::Fixed)
                    {
                        return false;
                    }
                    cur = parent;
                }
                _ => {
                    cur = parent;
                }
            }
        }
        false
    }

    fn img_has_definite_box(&self, js: &JsRuntime, node_id: NodeId, style: &ComputedStyle) -> bool {
        use ferrum_css::{IntrinsicSize, LengthVal};
        if style.min_width_intrinsic != IntrinsicSize::None
            || style.max_width_intrinsic != IntrinsicSize::None
        {
            return false;
        }
        let definite_w = style.width_intrinsic == IntrinsicSize::None
            && match &style.width {
                LengthVal::Px(_) => true,
                LengthVal::Calc { percent, .. } if *percent == 0.0 => true,
                LengthVal::Auto | LengthVal::None => false,
                _ => self.parent_has_definite_width(js, node_id),
            };
        let definite_h = style.height_intrinsic == IntrinsicSize::None
            && match &style.height {
                LengthVal::Px(_) => true,
                LengthVal::Calc { percent, .. } if *percent == 0.0 => true,
                LengthVal::Auto | LengthVal::None => false,
                _ => self.parent_has_definite_height(js, node_id),
            };
        if definite_w && definite_h {
            return true;
        }
        if style.aspect_ratio.is_some() {
            if definite_w && matches!(style.height, LengthVal::Auto | LengthVal::None) {
                return true;
            }
            if definite_h && matches!(style.width, LengthVal::Auto | LengthVal::None) {
                return true;
            }
        }
        false
    }

    fn image_decode_needs_layout(
        &self,
        keys: &[&str],
        old_dims: Option<(u32, u32)>,
        new_dims: (u32, u32),
    ) -> bool {
        if self.layout.is_none() || self.needs_style_and_layout {
            return true;
        }
        if old_dims == Some(new_dims) {
            return false;
        }
        let Some(js) = self.js.as_ref() else {
            return true;
        };
        for (&node_id, selection) in &js.doc.image_sources {
            if !keys.contains(&selection.key()) {
                continue;
            }
            let Some(style) = self.styles.get(&node_id) else {
                continue;
            };
            if style.display == ferrum_css::Display::None {
                continue;
            }
            if !self.img_has_definite_box(js, node_id, style) {
                return true;
            }
        }
        for (&node_id, style) in self.styles.iter() {
            if style.display == ferrum_css::Display::None {
                continue;
            }
            if style
                .content_url
                .as_deref()
                .is_some_and(|u| keys.contains(&u))
            {
                return true;
            }
            if let Some(el) = js.doc.as_element(node_id) {
                if el.tag_name == "input"
                    && el
                        .get_attr("type")
                        .is_some_and(|t| t.eq_ignore_ascii_case("image"))
                    && el.get_attr("src").is_some_and(|u| keys.contains(&u))
                {
                    return true;
                }
                if el.tag_name == "object"
                    && el.get_attr("data").is_some_and(|u| keys.contains(&u))
                {
                    return true;
                }
                if el.tag_name == "video"
                    && el.get_attr("poster").is_some_and(|u| keys.contains(&u))
                {
                    return true;
                }
                if el.tag_name == "img"
                    && !js.doc.image_sources.contains_key(&node_id)
                    && el.get_attr("src").is_some_and(|u| keys.contains(&u))
                    && !self.img_has_definite_box(js, node_id, style)
                {
                    return true;
                }
            }
        }
        false
    }

    pub(super) fn decoded_image(&mut self, raw_src: String, image: Option<ImageResource>) {
        // Account for the decoded pixels across all frames, not the compressed response length.
        // Full-resolution pixels are shared by layout, scripting and painting.
        let now = std::time::Instant::now();
        let image = image
            .filter(|img| {
                self.image_queue.bytes.saturating_add(img.decoded_byte_len()) <= 384 * 1024 * 1024
            })
            .map(|mut img| {
                if img.is_animated() {
                    let frame_idx = self.image_animations.register(&img, now);
                    img.set_frame_index(frame_idx);
                }
                img
            });
        let is_animated = image.as_ref().is_some_and(ImageResource::is_animated);
        let success = image.is_some();
        let aliases = self
            .image_queue
            .aliases
            .remove(&raw_src)
            .unwrap_or_default();
        let needs_layout = if let Some(img) = image.as_ref() {
            let old_dims = self.images.get(&raw_src).map(|old| (old.width, old.height));
            let mut keys: Vec<&str> = Vec::with_capacity(1 + aliases.len());
            keys.push(&raw_src);
            for alias in &aliases {
                keys.push(alias);
            }
            self.image_decode_needs_layout(&keys, old_dims, (img.width, img.height))
        } else {
            false
        };
        let aliases_for_damage = aliases.clone();
        for alias in aliases {
            if let Some(image) = image.as_ref() {
                self.images_layout_revision = self.images_layout_revision.wrapping_add(1);
                self.images.insert(alias.clone(), image.clone());
                if let Some(js) = &mut self.js {
                    // Sync before load handlers (or any geometry read) can
                    // run: incremental layout fingerprints the script side.
                    js.view.images_layout_revision = self.images_layout_revision;
                    if needs_layout {
                        js.view.invalidate();
                    }
                    js.images.insert(alias.clone(), image.clone());
                }
            } else {
                self.image_queue.failed.insert(alias.clone());
            }
            if let Some(js) = &mut self.js {
                js.finish_image_url(&alias, success);
            }
        }
        if let Some(image) = image {
            let new_bytes = image.decoded_byte_len();
            self.images_layout_revision =
                self.images_layout_revision.wrapping_add(1);
            if let Some(js) = &mut self.js {
                // Sync before load handlers (or any geometry read) can run.
                // Merge both counters first (the script side may be ahead),
                // then advance past both: a decode after a selection-forced
                // layout must move the fingerprint off the published value.
                let merged = self
                    .images_layout_revision
                    .max(js.view.images_layout_revision);
                self.images_layout_revision = merged.wrapping_add(1);
                js.view.images_layout_revision = self.images_layout_revision;
            }
            if let Some(old) = self.images.insert(raw_src.clone(), image.clone()) {
                self.image_queue.bytes = self
                    .image_queue
                    .bytes
                    .saturating_sub(old.decoded_byte_len());
                if old.is_animated() && old.identity() != image.identity() {
                    self.image_animations.retain_present(&self.images);
                }
            }
            self.image_queue.bytes = self.image_queue.bytes.saturating_add(new_bytes);
            if needs_layout {
                self.needs_style_and_layout = true;
            }
            self.video_only_nodes.clear();
            // When an image decodes into an already-sized box (`!needs_layout`),
            // record localized damage rects for the referencing nodes in EVERY
            // retained buffer slot instead of clearing `retained_scroll_bufs` globally.
            let mut localized_image_damage = false;
            if !needs_layout && !self.retained_scroll_bufs.is_empty() {
                let mut keys: Vec<&str> = Vec::with_capacity(1 + aliases_for_damage.len());
                keys.push(&raw_src);
                for alias in &aliases_for_damage {
                    keys.push(alias.as_str());
                }
                let style_uses_key = |s: &ComputedStyle| -> bool {
                    s.background_image_urls().into_iter().any(|u| keys.contains(&u))
                        || s.mask_image_url.as_deref().is_some_and(|u| keys.contains(&u))
                        || s.content_url.as_deref().is_some_and(|u| keys.contains(&u))
                };
                let mut targets: Vec<NodeId> = Vec::new();
                let mut svg_roots: Vec<NodeId> = Vec::new();
                let mut overflowed = false;
                if let Some(js) = self.js.as_ref() {
                    let push_target = |targets: &mut Vec<NodeId>, overflowed: &mut bool, id: NodeId| {
                        if !targets.contains(&id) {
                            targets.push(id);
                            if targets.len() > 32 {
                                *overflowed = true;
                            }
                        }
                    };
                    for (&nid, sel) in &js.doc.image_sources {
                        if keys.contains(&sel.key()) {
                            push_target(&mut targets, &mut overflowed, nid);
                            if overflowed {
                                break;
                            }
                        }
                    }
                    if !overflowed {
                        for (&nid, st) in self.styles.iter() {
                            if st.display == ferrum_css::Display::None {
                                continue;
                            }
                            let before_uses = st.before_block.as_deref().is_some_and(|b| {
                                b.display != ferrum_css::Display::None && style_uses_key(b)
                            });
                            let after_uses = st.after_block.as_deref().is_some_and(|a| {
                                a.display != ferrum_css::Display::None && style_uses_key(a)
                            });
                            if before_uses || after_uses {
                                let pseudo_contained = |p: Option<&ComputedStyle>| -> bool {
                                    let Some(p) = p else { return true };
                                    if p.display == ferrum_css::Display::None || !style_uses_key(p)
                                    {
                                        return true;
                                    }
                                    if p.position == ferrum_css::Position::Fixed {
                                        return false;
                                    }
                                    if !st.overflow_hidden
                                        || st.overflow_x == ferrum_css::style::Overflow::Visible
                                        || st.overflow_y == ferrum_css::style::Overflow::Visible
                                        || !self
                                            .layout
                                            .as_ref()
                                            .is_some_and(|lt| lt.node_clips_pseudo_children(nid))
                                    {
                                        return false;
                                    }
                                    if p.position == ferrum_css::Position::Absolute
                                        && st.position == ferrum_css::Position::Static
                                        && !st.establishes_containing_block()
                                    {
                                        return false;
                                    }
                                    true
                                };
                                if !pseudo_contained(st.before_block.as_deref())
                                    || !pseudo_contained(st.after_block.as_deref())
                                {
                                    // Unclipped `::before`/`::after` (e.g. abspos outside
                                    // host border box) cannot be localized to host rect.
                                    overflowed = true;
                                    break;
                                }
                            }
                            let mut uses_key = style_uses_key(st) || before_uses || after_uses;
                            let mut damage_id = nid;
                            if !uses_key && let Some(el) = js.doc.as_element(nid) {
                                match el.tag_name.as_str() {
                                    "img" => {
                                        uses_key = el
                                            .get_attr("src")
                                            .is_some_and(|u| keys.contains(&u));
                                    }
                                    "input"
                                        if el
                                            .get_attr("type")
                                            .is_some_and(|t| t.eq_ignore_ascii_case("image")) =>
                                    {
                                        uses_key = el
                                            .get_attr("src")
                                            .is_some_and(|u| keys.contains(&u));
                                    }
                                    "object" => {
                                        uses_key = el
                                            .get_attr("data")
                                            .is_some_and(|u| keys.contains(&u));
                                    }
                                    "video" => {
                                        uses_key = el
                                            .get_attr("poster")
                                            .is_some_and(|u| keys.contains(&u));
                                    }
                                    "image" if el.namespace == ferrum_html::Namespace::Svg => {
                                        let href = el
                                            .get_attr("href")
                                            .or_else(|| el.get_attr("xlink:href"));
                                        if href.is_some_and(|u| keys.contains(&u)) {
                                            let mut cur = js.doc.nodes.get(nid.0).and_then(|n| n.parent);
                                            let mut root_svg = None;
                                            while let Some(p) = cur {
                                                if js.doc.as_element(p).is_some_and(|e| e.tag_name == "svg") {
                                                    root_svg = Some(p);
                                                    break;
                                                }
                                                cur = js.doc.nodes.get(p.0).and_then(|n| n.parent);
                                            }
                                            if let Some(svg_root) = root_svg {
                                                uses_key = true;
                                                damage_id = svg_root;
                                                if !svg_roots.contains(&svg_root) {
                                                    svg_roots.push(svg_root);
                                                }
                                            } else {
                                                overflowed = true;
                                                break;
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            if uses_key {
                                if js.doc.as_element(nid).is_some_and(|el| {
                                    matches!(el.tag_name.as_str(), "html" | "body")
                                }) {
                                    // `<html>` / `<body>` backgrounds can propagate across
                                    // the entire viewport canvas beyond the element's border box.
                                    overflowed = true;
                                    break;
                                }
                                push_target(&mut targets, &mut overflowed, damage_id);
                                if overflowed {
                                    break;
                                }
                            }
                        }
                    }
                }
                if overflowed {
                    self.svg_cache.clear();
                    self.svg_cache_fingerprints.clear();
                } else if !svg_roots.is_empty() {
                    self.svg_cache
                        .retain(|k, _| !svg_roots.contains(&k.0));
                    self.svg_cache_fingerprints
                        .retain(|svg_id, _| !svg_roots.contains(svg_id));
                }
                if !overflowed
                    && self
                        .retained_scroll_bufs
                        .iter()
                        .all(|entry| entry.pending_damage_nodes.len() + targets.len() <= 128)
                {
                    let images_len = self.images.len();
                    for entry in &mut self.retained_scroll_bufs {
                        for &nid in &targets {
                            if !entry.pending_damage_nodes.contains(&nid) {
                                entry.pending_damage_nodes.push(nid);
                            }
                        }
                        entry.images_len = images_len;
                    }
                    localized_image_damage = true;
                }
            }
            if !localized_image_damage {
                self.bump_paint_epoch();
            }
            self.needs_repaint = true;
            self.image_queue.failed.remove(&raw_src);
            if let Some(js) = &mut self.js {
                if needs_layout {
                    js.view.invalidate();
                }
                js.images.insert(raw_src.clone(), image);
            }
        } else {
            self.image_queue.failed.insert(raw_src.clone());
        }
        if let Some(js) = &mut self.js {
            js.finish_image_url(&raw_src, success);
        }
        if is_animated || !self.image_animations.is_empty() {
            self.sync_rendered_image_animations(now);
        }
    }

    /// Reconciles which animated image tracks currently have at least one rendered
    /// consumer in the active flat tree. Detached `new Image()` probes, removed/replaced
    /// `<img>` elements, and consumers hidden with `display:none` (directly or on any
    /// ancestor) are paused and excluded from repaint-driving scheduling until rendered.
    pub(super) fn sync_rendered_image_animations(&mut self, now: std::time::Instant) {
        if self.image_animations.is_empty() {
            return;
        }
        let mut rendered_ids: HashSet<usize> = HashSet::new();
        let images = &self.images;
        fn mark_key(
            images: &HashMap<String, ImageResource>,
            rendered_ids: &mut HashSet<usize>,
            key: &str,
        ) {
            if let Some(img) = images.get(key)
                && img.is_animated()
            {
                rendered_ids.insert(img.identity());
            }
        }
        fn mark_style(
            images: &HashMap<String, ImageResource>,
            rendered_ids: &mut HashSet<usize>,
            s: &ComputedStyle,
        ) {
            for u in s.background_image_urls() {
                mark_key(images, rendered_ids, u);
            }
            if let Some(ref u) = s.mask_image_url {
                mark_key(images, rendered_ids, u);
            }
            if let Some(ref u) = s.content_url {
                mark_key(images, rendered_ids, u);
            }
        }
        if let Some(js) = &self.js {
            let mut stack = vec![js.doc.root()];
            while let Some(nid) = stack.pop() {
                if let Some(st) = self.styles.get(&nid) {
                    if st.display == ferrum_css::Display::None {
                        continue;
                    }
                    if st.display != ferrum_css::Display::Contents {
                        mark_style(images, &mut rendered_ids, st);
                    }
                    if let Some(ref b) = st.before_block
                        && b.display != ferrum_css::Display::None
                    {
                        mark_style(images, &mut rendered_ids, b);
                    }
                    if let Some(ref a) = st.after_block
                        && a.display != ferrum_css::Display::None
                    {
                        mark_style(images, &mut rendered_ids, a);
                    }
                }
                if let Some(el) = js.doc.as_element(nid) {
                    if matches!(el.tag_name.as_str(), "head" | "script" | "style" | "template")
                        || (self.js_enabled && el.tag_name == "noscript")
                    {
                        continue;
                    }
                    if let Some(sel) = js.doc.image_sources.get(&nid) {
                        mark_key(images, &mut rendered_ids, sel.key());
                    }
                    match el.tag_name.as_str() {
                        "input"
                            if el
                                .get_attr("type")
                                .is_some_and(|t| t.eq_ignore_ascii_case("image")) =>
                        {
                            if let Some(src) = el.get_attr("src") {
                                mark_key(images, &mut rendered_ids, src);
                            }
                        }
                        "object" => {
                            if let Some(data) = el.get_attr("data") {
                                mark_key(images, &mut rendered_ids, data);
                            }
                        }
                        "video" => {
                            if let Some(poster) = el.get_attr("poster") {
                                mark_key(images, &mut rendered_ids, poster);
                            }
                        }
                        "image" if el.namespace == ferrum_html::Namespace::Svg => {
                            if let Some(href) =
                                el.get_attr("href").or_else(|| el.get_attr("xlink:href"))
                            {
                                mark_key(images, &mut rendered_ids, href);
                            }
                        }
                        _ => {}
                    }
                }
                for child in js.doc.flat_children(nid) {
                    stack.push(child);
                }
            }
        }
        self.image_animations
            .set_rendered_ids(&rendered_ids, now, self.page_visible);
    }

    /// Returns `true` when `raw_src` (or any pending alias) is referenced exclusively
    /// by detached `<img>` / `new Image()` probe elements not connected to the document.
    pub(super) fn is_detached_only_image_probe(&self, raw_src: &str) -> bool {
        let Some(js) = &self.js else {
            return false;
        };
        let aliases = self.image_queue.aliases.get(raw_src);
        let matches_key = |key: &str| {
            key == raw_src || aliases.is_some_and(|list| list.iter().any(|a| a == key))
        };
        let mut saw_any = false;
        for (&nid, sel) in &js.doc.image_sources {
            if matches_key(sel.key()) {
                saw_any = true;
                if js.doc.composed_root(nid) == js.doc.root() {
                    return false;
                }
            }
        }
        saw_any
    }

    pub(super) fn register_image_resource(&mut self, img: &mut ImageResource) {
        if img.is_animated() {
            let frame_idx = self
                .image_animations
                .register(img, std::time::Instant::now());
            img.set_frame_index(frame_idx);
        }
    }

    pub(super) fn set_image_animations_visible(
        &mut self,
        visible: bool,
        now: std::time::Instant,
    ) {
        if visible {
            self.image_animations.resume(now);
        } else {
            self.image_animations.pause(now);
        }
        for child in self.frames.child_tabs_mut() {
            child.set_image_animations_visible(visible, now);
        }
    }

    pub(super) fn advance_animated_images(&mut self) -> bool {
        self.advance_animated_images_at(std::time::Instant::now())
    }

    pub(crate) fn advance_animated_images_at(&mut self, now: std::time::Instant) -> bool {
        if !self.page_visible {
            return false;
        }
        self.advance_animated_images_at_inner(now)
    }

    pub(super) fn advance_animated_images_at_inner(&mut self, now: std::time::Instant) -> bool {
        let own_changed = self.image_animations.advance(&mut self.images, now);
        let child_changed = self.advance_child_image_animations_at(now);
        let changed = own_changed || child_changed;
        if changed {
            self.video_only_nodes.clear();
            self.bump_paint_epoch();
            self.needs_repaint = true;
        }
        changed
    }
}

#[cfg(test)]
mod stop_loading_tests {
    use super::*;

    #[test]
    fn stop_loading_preserves_decoded_image_byte_accounting_and_clears_canceled_state() {
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("https://example.test/images.html").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 640., 480.);
        tab.install_html_document(
            url,
            "<!doctype html><body><img id='p' src='https://example.test/a.png'></body>".into(),
            None,
            None,
            &mut storage,
        );

        let decoded = ImageResource::from(RgbaImage::new(64, 64));
        let expected_bytes = decoded.data.len();
        tab.fetched_img_urls
            .insert("https://example.test/a.png".into());
        tab.image_queue.original.insert(
            "https://example.test/a.png".into(),
            "https://example.test/a.png".into(),
        );
        tab.decoded_image("https://example.test/a.png".into(), Some(decoded));
        assert_eq!(tab.image_queue.bytes, expected_bytes);

        // Simulate a pending lazy/in-flight image that gets canceled by Stop.
        let img_id = tab.doc().unwrap().get_element_by_id("p").unwrap();
        tab.image_queue.lazy.insert(img_id);
        tab.fetched_img_urls
            .insert("https://example.test/pending.png".into());
        tab.image_queue.original.insert(
            "https://example.test/pending.png".into(),
            "https://example.test/pending.png".into(),
        );
        tab.image_queue.aliases.insert(
            "https://example.test/pending.png".into(),
            vec!["/pending.png".into()],
        );
        // Simulate 384 MiB - 1024 bytes already accounted for in retained images.
        tab.image_queue.bytes = 384 * 1024 * 1024 - 1024;

        // Queue incremental image work (one connected <img> connect/attr hook
        // and one script-visible source change) that Stop must discard.
        let body = tab.doc().unwrap().body().unwrap();
        let queued = tab
            .js
            .as_mut()
            .unwrap()
            .doc
            .create_element("img", ferrum_html::Namespace::Html, vec![]);
        tab.js
            .as_mut()
            .unwrap()
            .doc
            .set_attribute(queued, "src", "https://example.test/canceled.png");
        tab.js
            .as_mut()
            .unwrap()
            .doc
            .append_child(body, queued);
        tab.js
            .as_mut()
            .unwrap()
            .eval_script("document.getElementById('p').setAttribute('sizes', '50vw')")
            .unwrap();
        assert!(tab.js.as_ref().unwrap().has_changed_images());

        tab.stop_loading();
        {
            let js = tab.js.as_mut().unwrap();
            let (pending, overflow) = js.doc.take_pending_images();
            assert!(pending.is_empty() && !overflow, "Stop must drain queued images");
            assert!(
                !js.has_changed_images(),
                "Stop must drain pending image attr changes"
            );
        }

        assert!(tab.image_queue.lazy.is_empty());
        assert!(tab.image_queue.aliases.is_empty());
        assert!(tab.fetched_img_urls.contains("https://example.test/a.png"));
        assert!(!tab.fetched_img_urls.contains("https://example.test/pending.png"));
        assert!(!tab
            .image_queue
            .original
            .contains_key("https://example.test/pending.png"));
        assert_eq!(tab.image_queue.bytes, 384 * 1024 * 1024 - 1024);

        // A new decoded image exceeding the remaining 1024-byte budget must still be rejected.
        let over_limit = ImageResource::from(RgbaImage::new(32, 32)); // 4096 bytes > 1024
        tab.decoded_image("https://example.test/over.png".into(), Some(over_limit));
        assert!(!tab.images.contains_key("https://example.test/over.png"));
        assert!(tab.image_queue.failed.contains("https://example.test/over.png"));
    }

    fn solid_rgba(w: u32, h: u32, rgba: [u8; 4]) -> RgbaImage {
        let mut img = RgbaImage::new(w, h);
        for px in img.data.chunks_exact_mut(4) {
            px.copy_from_slice(&rgba);
        }
        img
    }

    #[test]
    fn tab_animated_image_advances_repaints_schedules_deadline_and_respects_loop_count() {
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("https://example.test/anim.html").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 128., 128.);
        tab.install_html_document(
            url,
            "<!doctype html><head><link rel='icon' href='data:,'></head><body style='margin:0'><img id='a' src='https://example.test/anim.gif' width='32' height='32'></body>".into(),
            None,
            None,
            &mut storage,
        );
        // Cancel the synthetic external image fetch so the tab is otherwise idle.
        tab.stop_loading();
        // Flush any initial DOM/load microtasks so `has_fast_active_work()` settles to false.
        tab.tick(&mut storage);

        let frames = vec![
            ferrum_image::AnimationFrame {
                image: solid_rgba(16, 16, [255, 0, 0, 255]),
                delay_ms: 200,
            },
            ferrum_image::AnimationFrame {
                image: solid_rgba(16, 16, [0, 255, 0, 255]),
                delay_ms: 150,
            },
            ferrum_image::AnimationFrame {
                image: solid_rgba(16, 16, [0, 0, 255, 255]),
                delay_ms: 100,
            },
        ];
        let anim = ImageResource::from_frames(frames, 2).expect("animated resource");
        let expected_bytes = anim.decoded_byte_len();
        assert_eq!(expected_bytes, 16 * 16 * 4 * 3);

        tab.decoded_image("https://example.test/anim.gif".into(), Some(anim));
        // A manually injected completion now keeps the host awake until
        // delivery. Check animation pacing only after that independent task.
        assert!(tab.has_fast_active_work());
        let js = tab.js.as_mut().unwrap();
        assert!(js.has_pending_image_events());
        js.flush_image_events();
        assert!(!js.has_pending_image_events());
        assert_eq!(tab.image_queue.bytes, expected_bytes);
        assert!(tab.has_active_image_animations());
        assert!(tab.has_active_work());
        assert!(!tab.has_fast_active_work());

        let d0 = tab
            .next_image_animation_deadline()
            .expect("frame 0 deadline");
        let mut fonts = FontSystem::new();
        let mut painter = Painter::new(64, 64);
        let vp = Rect {
            x: 0.,
            y: 0.,
            width: 64.,
            height: 64.,
        };
        tab.paint(&mut painter, &mut fonts, vp, false);
        tab.needs_repaint = false;
        // Frame 0 rendered Red (0xFF_FF_00_00 in ARGB u32).
        assert_eq!(painter.pixels[8 * 64 + 8], 0xFFFF_0000);

        // Before frame 0 deadline: must NOT advance or mark repaint dirty.
        assert!(!tab.advance_animated_images_at(d0 - std::time::Duration::from_millis(50)));
        assert!(!tab.needs_repaint);

        // At frame 0 deadline -> advances to Frame 1 (Green), marks repaint dirty!
        assert!(tab.advance_animated_images_at(d0));
        assert!(tab.needs_repaint);
        assert_eq!(tab.images["https://example.test/anim.gif"].frame_index(), 1);
        assert_eq!(
            tab.js.as_ref().unwrap().images["https://example.test/anim.gif"].frame_index(),
            0,
            "script/canvas image cache must keep its frame cursor independent of display playback"
        );
        tab.paint(&mut painter, &mut fonts, vp, false);
        tab.needs_repaint = false;
        assert_eq!(painter.pixels[8 * 64 + 8], 0xFF00_FF00);

        // Frame 1 -> Frame 2 (Blue) at d0 + 150ms.
        let d1 = tab.next_image_animation_deadline().unwrap();
        assert_eq!(d1, d0 + std::time::Duration::from_millis(150));
        assert!(tab.advance_animated_images_at(d1));
        assert!(tab.needs_repaint);
        tab.paint(&mut painter, &mut fonts, vp, false);
        tab.needs_repaint = false;
        assert_eq!(painter.pixels[8 * 64 + 8], 0xFF00_00FF);
        // Play 1 finished frame 2, but loop_count == 2 -> still active!
        assert!(tab.has_active_image_animations());

        // Frame 2 wraps back to Frame 0 (Red) for play 2 at d1 + 100ms.
        let d2 = tab.next_image_animation_deadline().unwrap();
        assert_eq!(d2, d1 + std::time::Duration::from_millis(100));
        assert!(tab.advance_animated_images_at(d2));
        assert_eq!(tab.images["https://example.test/anim.gif"].frame_index(), 0);

        // Play 2: Frame 0 -> Frame 1 -> Frame 2 (final play stops on Frame 2!).
        let d3 = tab.next_image_animation_deadline().unwrap();
        assert!(tab.advance_animated_images_at(d3));
        assert_eq!(tab.images["https://example.test/anim.gif"].frame_index(), 1);
        let d4 = tab.next_image_animation_deadline().unwrap();
        assert!(tab.advance_animated_images_at(d4));
        assert_eq!(tab.images["https://example.test/anim.gif"].frame_index(), 2);

        // Finite loop_count=2 is now complete: no more active work or deadlines!
        assert!(!tab.has_active_image_animations());
        assert!(!tab.has_active_work());
        assert!(tab.next_image_animation_deadline().is_none());
        tab.needs_repaint = false;
        assert!(!tab.advance_animated_images_at(d4 + std::time::Duration::from_secs(10)));
        assert!(!tab.needs_repaint);
        assert_eq!(tab.images["https://example.test/anim.gif"].frame_index(), 2);
    }

    #[test]
    fn unrendered_detached_or_removed_animated_images_pause_repaints_until_attached() {
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("https://example.test/detached.html").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 128., 128.);
        tab.install_html_document(
            url,
            "<!doctype html><head><link rel='icon' href='data:,'></head><body><script>window.__img = new Image(); window.__img.src = 'https://example.test/loop.gif';</script></body>".into(),
            None,
            None,
            &mut storage,
        );
        let mut fonts = FontSystem::new();
        let mut painter = Painter::new(64, 64);
        let vp = Rect { x: 0., y: 0., width: 64., height: 64. };
        tab.paint(&mut painter, &mut fonts, vp, false);
        tab.stop_loading();
        tab.tick(&mut storage);

        let frames = vec![
            ferrum_image::AnimationFrame {
                image: solid_rgba(8, 8, [255, 0, 0, 255]),
                delay_ms: 100,
            },
            ferrum_image::AnimationFrame {
                image: solid_rgba(8, 8, [0, 255, 0, 255]),
                delay_ms: 100,
            },
        ];
        let anim = ImageResource::from_frames(frames, 0).unwrap(); // infinite loop
        tab.decoded_image("https://example.test/loop.gif".into(), Some(anim));
        // A detached Image still receives load/error exactly once. It must
        // not keep a running animation deadline after that event.
        assert!(tab.has_active_work());
        let js = tab.js.as_mut().unwrap();
        assert!(js.has_pending_image_events());
        js.flush_image_events();
        assert!(!js.has_pending_image_events());
        tab.needs_repaint = false;

        // Detached `new Image()` has no rendered consumer: must NOT schedule deadlines or repaint!
        assert!(!tab.has_active_image_animations());
        assert!(!tab.has_active_work());
        assert!(tab.next_image_animation_deadline().is_none());
        let later = std::time::Instant::now() + std::time::Duration::from_secs(5);
        assert!(!tab.advance_animated_images_at(later));
        assert!(!tab.needs_repaint);

        // Attaching the `<img>` to `document.body` activates the timeline and repaints on frame change.
        tab.js
            .as_mut()
            .unwrap()
            .eval_script("document.body.appendChild(window.__img);")
            .unwrap();
        tab.tick(&mut storage);
        assert!(tab.has_active_image_animations());
        let d0 = tab.next_image_animation_deadline().expect("active deadline after attach");
        tab.needs_repaint = false;
        assert!(tab.advance_animated_images_at(d0));
        assert!(tab.needs_repaint);
        assert_eq!(tab.images["https://example.test/loop.gif"].frame_index(), 1);

        // Removing the `<img>` stops scheduling and prevents further repaints.
        tab.js
            .as_mut()
            .unwrap()
            .eval_script("window.__img.remove();")
            .unwrap();
        tab.tick(&mut storage);
        assert!(!tab.has_active_image_animations());
        assert!(tab.next_image_animation_deadline().is_none());
        tab.needs_repaint = false;
        assert!(!tab.advance_animated_images_at(d0 + std::time::Duration::from_secs(5)));
        assert!(!tab.needs_repaint);
    }

    #[test]
    fn tick_input_preserves_animated_image_repaint_with_promoted_video_overlay() {
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("https://example.test/video_and_gif.html").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 128., 128.);
        tab.install_html_document(
            url,
            "<!doctype html><head><link rel='icon' href='data:,'></head><body><video id='v'></video><img id='g' src='https://example.test/spinner.gif'></body>".into(),
            None,
            None,
            &mut storage,
        );
        tab.stop_loading();
        tab.tick(&mut storage);

        let frames = vec![
            ferrum_image::AnimationFrame {
                image: solid_rgba(8, 8, [255, 0, 0, 255]),
                delay_ms: 100,
            },
            ferrum_image::AnimationFrame {
                image: solid_rgba(8, 8, [0, 255, 0, 255]),
                delay_ms: 100,
            },
        ];
        let anim = ImageResource::from_frames(frames, 1).unwrap();
        tab.decoded_image("https://example.test/spinner.gif".into(), Some(anim));

        // Force the animated image's frame boundary into the past so `tick_input` advances it.
        let now = std::time::Instant::now();
        let video_id = tab.doc().unwrap().get_element_by_id("v").unwrap();
        tab.promoted_video_node = Some(video_id);
        tab.video_only_nodes.push(video_id);
        tab.last_full_js_tick_at = Some(now);
        tab.needs_style_and_layout = false;
        tab.needs_repaint = false;
        let id = tab.images["https://example.test/spinner.gif"].identity();
        tab.image_animations
            .tracks
            .get_mut(&id)
            .unwrap()
            .next_deadline = now - std::time::Duration::from_millis(5);

        tab.tick_input(&mut storage);

        assert_eq!(tab.images["https://example.test/spinner.gif"].frame_index(), 1);
        assert!(tab.needs_repaint);
        assert!(
            tab.video_only_nodes.is_empty(),
            "animated image frame change during tick_input must clear video_only_nodes"
        );
        // A dirty promoted video frame arriving on the same scroll tick as an image transition
        // (or on a follow-up tick while a non-video repaint is still pending) must NOT re-enter
        // the video-only fast path and drop CPU painting.
        let bumped = tab.apply_scroll_dirty_media(vec![video_id], false);
        assert!(bumped);
        assert!(tab.video_only_nodes.is_empty());
        assert!(!tab.is_video_overlay_only_update());
        // Follow-up scroll tick while CPU repaint is still pending preserves non-video dirtiness.
        tab.tick_input(&mut storage);
        assert!(tab.needs_repaint);
        assert!(tab.video_only_nodes.is_empty());
    }

    #[test]
    fn paint_only_hover_background_activates_and_pauses_preloaded_animated_image() {
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("https://example.test/hover_anim.html").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 128., 128.);
        tab.install_html_document(
            url,
            "<!doctype html><head><link rel='icon' href='data:,'><style>#box{width:32px;height:32px}#box:hover{background-image:url(https://example.test/hover.gif)}</style></head><body style='margin:0'><div id='box'></div><script>window.__preload = new Image(); window.__preload.src = 'https://example.test/hover.gif';</script></body>".into(),
            None,
            None,
            &mut storage,
        );
        let mut fonts = FontSystem::new();
        let mut painter = Painter::new(64, 64);
        let vp = Rect { x: 0., y: 0., width: 64., height: 64. };
        tab.paint(&mut painter, &mut fonts, vp, false);
        tab.stop_loading();
        tab.tick(&mut storage);

        let frames = vec![
            ferrum_image::AnimationFrame {
                image: solid_rgba(8, 8, [255, 0, 0, 255]),
                delay_ms: 100,
            },
            ferrum_image::AnimationFrame {
                image: solid_rgba(8, 8, [0, 255, 0, 255]),
                delay_ms: 100,
            },
        ];
        let anim = ImageResource::from_frames(frames, 0).unwrap();
        tab.decoded_image("https://example.test/hover.gif".into(), Some(anim));
        tab.paint(&mut painter, &mut fonts, vp, false);
        tab.needs_repaint = false;

        // Preloaded via detached `new Image()` and not hovered yet -> stays paused.
        assert!(!tab.has_active_image_animations());
        assert!(tab.next_image_animation_deadline().is_none());

        // Hover applies style changes (via `apply_hover_styles` + `ensure_layout`) and activates animation.
        let box_id = tab.doc().unwrap().get_element_by_id("box").unwrap();
        tab.interaction.hovered.insert(box_id);
        tab.hover_style_dirty = true;
        tab.hover_changed_nodes.push(box_id);
        tab.apply_hover_styles();
        tab.ensure_layout(&mut fonts);
        assert!(tab.has_active_image_animations(), "hover background must activate animation");
        let d0 = tab.next_image_animation_deadline().expect("active deadline on hover");
        tab.needs_repaint = false;
        assert!(tab.advance_animated_images_at(d0));
        assert!(tab.needs_repaint);
        assert_eq!(tab.images["https://example.test/hover.gif"].frame_index(), 1);

        // Leaving hover pauses the animation again.
        tab.interaction.hovered.clear();
        tab.hover_style_dirty = true;
        tab.hover_changed_nodes.push(box_id);
        tab.apply_hover_styles();
        tab.ensure_layout(&mut fonts);
        assert!(!tab.has_active_image_animations());
        assert!(tab.next_image_animation_deadline().is_none());
    }

    #[test]
    fn child_iframe_animated_image_advances_during_tick_input() {
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("https://example.test/parent.html").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 160., 160.);
        tab.install_html_document(
            url,
            "<!doctype html><head><link rel='icon' href='data:,'></head><body style='margin:0'><iframe id='f' width='64' height='64' style='border:0;display:block' srcdoc=\"<!doctype html><head><link rel='icon' href='data:,'></head><body style='margin:0'><img id='g' src='https://example.test/child.gif' width='64' height='64' style='display:block'></body>\"></iframe></body>".into(),
            None,
            None,
            &mut storage,
        );
        // Run initial tick to discover and load the srcdoc child iframe, then stop network fetches.
        tab.tick(&mut storage);
        tab.stop_loading();
        tab.tick(&mut storage);

        let frames = vec![
            ferrum_image::AnimationFrame {
                image: solid_rgba(16, 16, [255, 0, 0, 255]),
                delay_ms: 100,
            },
            ferrum_image::AnimationFrame {
                image: solid_rgba(16, 16, [0, 255, 0, 255]),
                delay_ms: 100,
            },
        ];
        let anim = ImageResource::from_frames(frames, 0).unwrap();
        {
            let child = tab
                .frames
                .child_tabs_mut()
                .next()
                .expect("child iframe tab");
            child.stop_loading();
            child.decoded_image("https://example.test/child.gif".into(), Some(anim));
        }

        let mut fonts = FontSystem::new();
        let mut painter = Painter::new(80, 80);
        let vp = Rect { x: 0., y: 0., width: 80., height: 80. };
        tab.paint(&mut painter, &mut fonts, vp, false);
        assert_eq!(painter.pixels[10 * 80 + 10] & 0x00FF_FFFF, 0x00FF_0000);

        let frame_id = tab.doc().unwrap().get_element_by_id("f").unwrap();
        assert!(tab.has_active_image_animations());
        assert!(tab.next_image_animation_deadline().is_some());

        // Simulate continuous scrolling on an otherwise idle page: `tick_input` must advance the
        // overdue child iframe animation, invalidate parent + child repaint, clear video_only_nodes,
        // and move the reported deadline into the future.
        let now = std::time::Instant::now();
        let overdue = now - std::time::Duration::from_millis(5);
        {
            let child = tab.frames.child_tabs_mut().next().unwrap();
            let track_id = child.images["https://example.test/child.gif"].identity();
            child
                .image_animations
                .tracks
                .get_mut(&track_id)
                .unwrap()
                .next_deadline = overdue;
            child.needs_repaint = false;
        }
        tab.last_full_js_tick_at = Some(now);
        tab.needs_style_and_layout = false;
        tab.needs_repaint = false;
        tab.video_only_nodes.push(frame_id);

        tab.tick_input(&mut storage);

        {
            let child = tab.frames.child_tabs().next().unwrap();
            assert_eq!(child.images["https://example.test/child.gif"].frame_index(), 1);
            assert!(child.needs_repaint, "child iframe must be marked dirty");
        }
        assert!(tab.needs_repaint, "parent tab must be marked dirty for child frame repaint");
        assert!(tab.video_only_nodes.is_empty());
        assert!(
            tab.next_image_animation_deadline().is_some_and(|d| d > now),
            "child animation deadline must advance instead of staying overdue"
        );

        // Repainting parent re-renders the child surface with frame 1 (green).
        tab.paint(&mut painter, &mut fonts, vp, false);
        assert_eq!(painter.pixels[10 * 80 + 10] & 0x00FF_FFFF, 0x0000_FF00);

        // Hiding and immediately restoring visibility before any full tick must also pause and
        // resume the child iframe's animation cleanly during subsequent scroll ticks.
        tab.set_page_activity(false, false);
        assert!(!tab.has_active_image_animations());
        assert!(tab.next_image_animation_deadline().is_none());
        tab.set_page_activity(true, true);
        assert!(tab.has_active_image_animations());
        let resumed_now = std::time::Instant::now();
        {
            let child = tab.frames.child_tabs_mut().next().unwrap();
            let track_id = child.images["https://example.test/child.gif"].identity();
            child
                .image_animations
                .tracks
                .get_mut(&track_id)
                .unwrap()
                .next_deadline = resumed_now - std::time::Duration::from_millis(5);
            child.needs_repaint = false;
        }
        tab.last_full_js_tick_at = Some(resumed_now);
        tab.needs_repaint = false;
        tab.tick_input(&mut storage);
        assert_eq!(
            tab.frames.child_tabs().next().unwrap().images["https://example.test/child.gif"]
                .frame_index(),
            0
        );
        assert!(tab.needs_repaint);
    }

    #[test]
    fn display_none_self_or_ancestor_pauses_and_resumes_animated_images() {
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("https://example.test/hidden_anim.html").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 128., 128.);
        tab.install_html_document(
            url,
            "<!doctype html><head><link rel='icon' href='data:,'><style>#wrap{display:none}#bg{width:16px;height:16px;background-image:url(https://example.test/bg.gif)}</style></head><body style='margin:0'><div id='wrap'><img id='a' src='https://example.test/a.gif'><div id='bg'></div></div><img id='b' style='display:none' src='https://example.test/b.gif'></body>".into(),
            None,
            None,
            &mut storage,
        );
        let mut fonts = FontSystem::new();
        let mut painter = Painter::new(64, 64);
        let vp = Rect { x: 0., y: 0., width: 64., height: 64. };
        tab.stop_loading();
        tab.tick(&mut storage);
        tab.paint(&mut painter, &mut fonts, vp, false);

        let make_anim = || {
            ImageResource::from_frames(
                vec![
                    ferrum_image::AnimationFrame {
                        image: solid_rgba(8, 8, [255, 0, 0, 255]),
                        delay_ms: 100,
                    },
                    ferrum_image::AnimationFrame {
                        image: solid_rgba(8, 8, [0, 255, 0, 255]),
                        delay_ms: 100,
                    },
                ],
                0,
            )
            .unwrap()
        };
        tab.decoded_image("https://example.test/a.gif".into(), Some(make_anim()));
        tab.decoded_image("https://example.test/b.gif".into(), Some(make_anim()));
        tab.decoded_image("https://example.test/bg.gif".into(), Some(make_anim()));
        tab.paint(&mut painter, &mut fonts, vp, false);
        tab.needs_repaint = false;

        // Hidden via self `display:none` (`#b`) or ancestor `display:none` (`#a`, `#bg`):
        // none may schedule wakeups or request repaints.
        assert!(!tab.has_active_image_animations());
        assert!(tab.next_image_animation_deadline().is_none());
        let future = std::time::Instant::now() + std::time::Duration::from_secs(5);
        assert!(!tab.advance_animated_images_at(future));
        assert!(!tab.needs_repaint);

        // Showing `#wrap` activates both `#a` and `#bg` while `#b` stays paused.
        tab.js
            .as_mut()
            .unwrap()
            .eval_script("document.getElementById('wrap').style.display = 'block';")
            .unwrap();
        tab.tick(&mut storage);
        tab.paint(&mut painter, &mut fonts, vp, false);
        tab.needs_repaint = false;
        assert!(tab.has_active_image_animations());
        let d0 = tab
            .next_image_animation_deadline()
            .expect("deadline after showing ancestor");
        assert!(tab.advance_animated_images_at(d0));
        assert!(tab.needs_repaint);
        assert_eq!(tab.images["https://example.test/a.gif"].frame_index(), 1);
        assert_eq!(tab.images["https://example.test/bg.gif"].frame_index(), 1);
        assert_eq!(tab.images["https://example.test/b.gif"].frame_index(), 0);

        // Hiding `#wrap` again immediately pauses both `#a` and `#bg`.
        tab.js
            .as_mut()
            .unwrap()
            .eval_script("document.getElementById('wrap').style.display = 'none';")
            .unwrap();
        tab.tick(&mut storage);
        tab.paint(&mut painter, &mut fonts, vp, false);
        tab.needs_repaint = false;
        assert!(!tab.has_active_image_animations());
        assert!(tab.next_image_animation_deadline().is_none());
        assert!(!tab.advance_animated_images_at(d0 + std::time::Duration::from_secs(5)));
        assert!(!tab.needs_repaint);
    }

    #[test]
    fn canvas_draw_image_uses_default_image_after_animation_advances() {
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("https://example.test/canvas_anim.html").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 128., 128.);
        tab.install_html_document(
            url,
            "<!doctype html><head><link rel='icon' href='data:,'></head><body style='margin:0'><img id='gif' src='https://example.test/a.gif' width='4' height='4'><img id='apng' src='https://example.test/a.png' width='4' height='4'><canvas id='c' width='4' height='4'></canvas></body>".into(),
            None,
            None,
            &mut storage,
        );
        tab.stop_loading();
        tab.tick(&mut storage);

        // 1. GIF-like animation (no distinct default image => frame 0 is Red, frame 1 is Green).
        let gif_anim = ImageResource::from_frames(
            vec![
                ferrum_image::AnimationFrame {
                    image: solid_rgba(4, 4, [255, 0, 0, 255]),
                    delay_ms: 100,
                },
                ferrum_image::AnimationFrame {
                    image: solid_rgba(4, 4, [0, 255, 0, 255]),
                    delay_ms: 100,
                },
            ],
            0,
        )
        .unwrap();
        // 2. APNG with distinct IDAT default image (Blue) outside animation frames ([Yellow, Cyan]).
        fn write_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            let mut crc = 0xFFFF_FFFFu32;
            for &b in kind.iter().chain(data.iter()) {
                crc ^= b as u32;
                for _ in 0..8 {
                    crc = if (crc & 1) != 0 {
                        (crc >> 1) ^ 0xEDB8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            out.extend_from_slice(&(!crc).to_be_bytes());
        }
        fn zlib_rgba(w: usize, h: usize, px: [u8; 4]) -> Vec<u8> {
            let mut raw = Vec::with_capacity(h * (1 + w * 4));
            for _ in 0..h {
                raw.push(0);
                for _ in 0..w {
                    raw.extend_from_slice(&px);
                }
            }
            let mut z = vec![0x78, 0x01, 0x01];
            let len = raw.len() as u16;
            z.extend_from_slice(&len.to_le_bytes());
            z.extend_from_slice(&(!len).to_le_bytes());
            z.extend_from_slice(&raw);
            let mut s1 = 1u32;
            let mut s2 = 0u32;
            for &b in &raw {
                s1 = (s1 + b as u32) % 65521;
                s2 = (s2 + s1) % 65521;
            }
            z.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());
            z
        }
        fn fctl(seq: u32) -> Vec<u8> {
            let mut b = Vec::with_capacity(26);
            b.extend_from_slice(&seq.to_be_bytes());
            b.extend_from_slice(&4u32.to_be_bytes());
            b.extend_from_slice(&4u32.to_be_bytes());
            b.extend_from_slice(&0u32.to_be_bytes());
            b.extend_from_slice(&0u32.to_be_bytes());
            b.extend_from_slice(&1u16.to_be_bytes());
            b.extend_from_slice(&10u16.to_be_bytes());
            b.push(0);
            b.push(0);
            b
        }
        fn fdat(seq: u32, z: &[u8]) -> Vec<u8> {
            let mut b = Vec::with_capacity(4 + z.len());
            b.extend_from_slice(&seq.to_be_bytes());
            b.extend_from_slice(z);
            b
        }
        let mut apng_bytes = vec![137, 80, 78, 71, 13, 10, 26, 10];
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&4u32.to_be_bytes());
        ihdr[4..8].copy_from_slice(&4u32.to_be_bytes());
        ihdr[8] = 8;
        ihdr[9] = 6;
        write_chunk(&mut apng_bytes, b"IHDR", &ihdr);
        let mut actl = [0u8; 8];
        actl[0..4].copy_from_slice(&2u32.to_be_bytes());
        write_chunk(&mut apng_bytes, b"acTL", &actl);
        write_chunk(&mut apng_bytes, b"IDAT", &zlib_rgba(4, 4, [0, 0, 255, 255]));
        write_chunk(&mut apng_bytes, b"fcTL", &fctl(0));
        write_chunk(&mut apng_bytes, b"fdAT", &fdat(1, &zlib_rgba(4, 4, [255, 255, 0, 255])));
        write_chunk(&mut apng_bytes, b"fcTL", &fctl(2));
        write_chunk(&mut apng_bytes, b"fdAT", &fdat(3, &zlib_rgba(4, 4, [0, 255, 255, 255])));
        write_chunk(&mut apng_bytes, b"IEND", &[]);
        let apng_anim = ferrum_image::decode_image_resource(&apng_bytes).unwrap();

        tab.decoded_image("https://example.test/a.gif".into(), Some(gif_anim));
        tab.decoded_image("https://example.test/a.png".into(), Some(apng_anim));

        // Advance both animations past frame 0 so display cursors are on frame 1!
        let d0 = tab.next_image_animation_deadline().unwrap();
        assert!(tab.advance_animated_images_at(d0 + std::time::Duration::from_millis(10)));
        assert_eq!(tab.images["https://example.test/a.gif"].frame_index(), 1);
        assert_eq!(tab.images["https://example.test/a.png"].frame_index(), 1);
        assert_eq!(tab.images["https://example.test/a.gif"].get_pixel(0, 0), [0, 255, 0, 255]);
        assert_eq!(tab.images["https://example.test/a.png"].get_pixel(0, 0), [0, 255, 255, 255]);

        // Canvas drawImage MUST sample frame 0 (Red) for GIF and distinct IDAT (Blue) for APNG.
        let res = tab
            .js
            .as_mut()
            .unwrap()
            .eval_script(
                "var c = document.getElementById('c'); \
                 var ctx = c.getContext('2d'); \
                 ctx.drawImage(document.getElementById('gif'), 0, 0); \
                 var g = ctx.getImageData(0, 0, 1, 1).data; \
                 ctx.clearRect(0, 0, 4, 4); \
                 ctx.drawImage(document.getElementById('apng'), 0, 0); \
                 var p = ctx.getImageData(0, 0, 1, 1).data; \
                 [g[0],g[1],g[2],g[3],p[0],p[1],p[2],p[3]].join(',');",
            )
            .unwrap();
        assert!(
            res.strict_eq(&ferrum_js::JsVal::str("255,0,0,255,0,0,255,255")),
            "expected GIF frame 0 (red) and APNG default IDAT (blue), got {res:?}"
        );
    }

    #[test]
    fn decoded_image_fixed_size_img_skips_relayout_while_auto_sized_triggers_relayout() {
        let mut storage = BrowserStorage::in_memory();
        let mut tab = Tab::empty(
            1,
            Url::parse("https://example.test/").unwrap(),
            HttpClient::new(),
            &storage,
            800.0,
            600.0,
        );
        tab.install_html_document(
            Url::parse("https://example.test/").unwrap(),
            r#"<!doctype html>
            <img id="fixed" src="https://example.test/fixed.png" width="100" height="100">
            <img id="auto" src="https://example.test/auto.png">
            <div style="height:auto"><div style="height:50%"><img id="pct" src="https://example.test/pct.png" style="width:100px;height:100%"></div></div>
            <object id="obj" data="https://example.test/obj.png">fallback</object>"#
                .into(),
            None,
            None,
            &mut storage,
        );
        let mut fonts = FontSystem::new();
        tab.ensure_layout(&mut fonts);
        assert!(tab.layout.is_some());
        tab.needs_style_and_layout = false;
        tab.needs_repaint = false;
        assert!(tab.js.as_ref().unwrap().view.is_valid());

        let img = ImageResource::from(RgbaImage::new(64, 48));
        tab.decoded_image("https://example.test/fixed.png".into(), Some(img.clone()));
        assert!(tab.needs_repaint, "fixed-size img decode must still trigger repaint");
        assert!(
            !tab.needs_style_and_layout,
            "fixed-size img decode must not trigger full style+layout"
        );
        assert!(
            tab.js.as_ref().unwrap().view.is_valid(),
            "fixed-size img decode must not invalidate js.view"
        );

        tab.needs_repaint = false;
        tab.decoded_image("https://example.test/auto.png".into(), Some(img.clone()));
        assert!(tab.needs_repaint, "auto-sized img decode must trigger repaint");
        assert!(
            tab.needs_style_and_layout,
            "auto-sized img decode must trigger style+layout"
        );

        tab.needs_style_and_layout = false;
        tab.needs_repaint = false;
        tab.decoded_image("https://example.test/pct.png".into(), Some(img.clone()));
        assert!(
            tab.needs_style_and_layout,
            "unresolved percentage-height ancestor chain must trigger style+layout"
        );

        tab.needs_style_and_layout = false;
        tab.needs_repaint = false;
        tab.decoded_image("https://example.test/obj.png".into(), Some(img));
        assert!(
            tab.needs_style_and_layout,
            "<object data=...> image decode must trigger style+layout"
        );
    }

    #[test]
    fn tick_input_drains_completed_rx_image_and_net_waker_fires() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let mut storage = BrowserStorage::in_memory();
        let mut tab = Tab::empty(
            1,
            Url::parse("https://example.test/").unwrap(),
            HttpClient::new(),
            &storage,
            800.0,
            600.0,
        );
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_clone = Arc::clone(&wakes);
        tab.set_net_waker(Arc::new(move || {
            wakes_clone.fetch_add(1, Ordering::SeqCst);
        }));
        tab.install_html_document(
            Url::parse("https://example.test/").unwrap(),
            r#"<!doctype html><img id="card" src="https://example.test/card.png" width="120" height="120">"#
                .into(),
            None,
            None,
            &mut storage,
        );
        let mut fonts = FontSystem::new();
        tab.ensure_layout(&mut fonts);
        // Simulate a recent full JS tick so `tick_input` does NOT fall back to `tick()`.
        tab.last_full_js_tick_at = Some(std::time::Instant::now());
        tab.needs_style_and_layout = false;
        tab.needs_repaint = false;

        let decoded = ImageResource::from(RgbaImage::new(120, 120));
        let raw_src = "https://example.test/card.png".to_string();
        tab.tx
            .send(NetWorkerMsg {
                req_id: 0,
                started_at: std::time::Instant::now(),
                generation: tab.fetch_generation,
                kind: NetResourceKind::Image {
                    raw_src: raw_src.clone(),
                },
                req_method: "GET".into(),
                req_url: raw_src.clone(),
                result: Err("synthetic".into()),
                decoded: Some(decoded),
                favicon: None,
                font: None,
                stylesheet: None,
                parsed_script: None,
                from_preload: false,
                no_store: false,
            })
            .unwrap();
        tab.tick_input(&mut storage);
        assert!(
            tab.images.contains_key(&raw_src),
            "tick_input must drain completed image deliveries from self.rx immediately"
        );
        assert!(tab.needs_repaint);
        assert!(
            !tab.needs_style_and_layout,
            "fixed-size img delivered during tick_input must stay repaint-only"
        );

        // Verify `net_waker` is invoked when a background network task completes.
        let req = HttpRequest::get(Url::parse("http://127.0.0.1:1/unreachable-waker-test").unwrap());
        tab.spawn_net_task(
            req,
            NetResourceKind::Image {
                raw_src: "http://127.0.0.1:1/unreachable-waker-test".into(),
            },
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while wakes.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            wakes.load(Ordering::SeqCst) > 0,
            "net_waker must be invoked when a network task finishes"
        );
    }

    #[test]
    fn responsive_picture_reselects_before_layout_for_cached_breakpoint_source() {
        let mut storage = BrowserStorage::in_memory();
        let url = Url::parse("https://example.test/picture.html").unwrap();
        let mut tab = Tab::empty(1, url.clone(), HttpClient::new(), &storage, 500., 400.);
        tab.install_html_document(
            url,
            r#"<!doctype html><body style="margin:0"><picture><source media="(min-width: 750px)" srcset="https://example.test/large.png 2x"><img id="photo" src="https://example.test/small.png"></picture></body>"#.into(),
            None,
            None,
            &mut storage,
        );
        tab.stop_loading();
        // Both resources are already decoded, so switching to the large one
        // produces no decode event that could trigger a relayout.
        tab.decoded_image(
            "https://example.test/small.png".into(),
            Some(ImageResource::from(RgbaImage::new(20, 12))),
        );
        tab.decoded_image(
            "https://example.test/large.png".into(),
            Some(ImageResource::from(RgbaImage::new(80, 48))),
        );
        let _ = tab.js.as_mut().unwrap().changed_images();
        tab.js.as_mut().unwrap().flush_image_events();
        let mut fonts = FontSystem::new();
        tab.ensure_layout(&mut fonts);
        let img = tab.doc().unwrap().get_element_by_id("photo").unwrap();
        let selected_key = |tab: &Tab| {
            tab.doc()
                .unwrap()
                .image_sources
                .get(&img)
                .map(|s| s.key().to_owned())
        };
        assert!(
            selected_key(&tab).is_some_and(|k| k.ends_with("small.png")),
            "500px viewport selects the fallback source"
        );
        let small_width = tab.layout.as_ref().unwrap().node_bounds[&img].width;
        assert!(
            (small_width - 20.).abs() < 0.1,
            "layout must use the small intrinsic width, got {small_width}"
        );

        // Resize across the breakpoint. Selection must happen before layout
        // so the box is sized from the large resource in the same pass.
        tab.set_viewport(800., 400., false);
        tab.ensure_layout(&mut fonts);
        assert!(
            selected_key(&tab).is_some_and(|k| k.ends_with("large.png")),
            "800px viewport selects the matching <source>"
        );
        let large_width = tab.layout.as_ref().unwrap().node_bounds[&img].width;
        assert!(
            (large_width - 40.).abs() < 0.1,
            "2x large intrinsic width must be used by this layout pass, got {large_width}"
        );
        assert!(
            tab.js.as_ref().unwrap().has_pending_image_events(),
            "switching to an already-decoded candidate still queues its load event"
        );

        // Zoom shrinks the CSS viewport (800 / 2 = 400 < 750) and switches back.
        tab.set_zoom(2.0);
        tab.ensure_layout(&mut fonts);
        assert!(
            selected_key(&tab).is_some_and(|k| k.ends_with("small.png")),
            "zoomed viewport falls back below the breakpoint"
        );
        let zoomed_width = tab.layout.as_ref().unwrap().node_bounds[&img].width;
        assert!(
            (zoomed_width - 20.).abs() < 0.1,
            "layout must reflect the small source after zoom, got {zoomed_width}"
        );
    }
}
