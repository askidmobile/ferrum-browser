//! Conservative back/forward page cache for the in-process Tab and the
//! worker-thread renderer. A parked document keeps its DOM, JS realm, styles,
//! layout, images, fonts and view state as one snapshot and restores locally
//! without network or parsing. Restores normally reuse the saved cascade and
//! layout; layout is recomputed only when tab-level viewport/theme/language
//! settings changed while parked, the target history entry is a sibling
//! pushState/replaceState entry, or a pageshow handler mutates the DOM.
//!
//! Pages with iframes are never cached (the top-level Host rejects any child
//! tab). Only `http`/`https` documents loaded with GET are eligible.
//!
//! The Windows production desktop uses the process-per-document renderer
//! (`worker::process::enabled()` after `initialize_desktop`). Documents in
//! that mode live in a restricted child process (the host `Tab` has no JS
//! runtime and the child has `http.renderer` set), so this cache rejects
//! that path (`tab_settled_for_cache`) and never stores or restores any
//! snapshot for it. Child-initiated cross-document navigations and browser
//! back/forward forwarded to the child dispatch `pagehide(false)` before
//! the host replaces the process; `pageshow` still fires for fresh
//! documents. Address-bar navigation and reload are intercepted on the
//! host and replace the child without dispatching `pagehide`; full
//! process-renderer lifecycle support is a separate task.
//! A tab's cache is private to that Tab/browsing context and is never shared
//! with another tab or process.
use super::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

/// At most two parked documents per tab. Eviction is oldest-parked-first
/// (FIFO); a restored document leaves the store and is reinserted as newest
/// if it is parked again.
const MAX_PAGES: usize = 2;
/// Per-tab accounting cap; oversized snapshots are refused before `pagehide`.
const MAX_TOTAL_BYTES: u64 = 192 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Store {
    pages: VecDeque<CachedPage>,
}

pub(super) struct CachedPage {
    /// History document-group key used for lookup.
    document: u64,
    /// Live `nav_generation` of the parked document realm.
    generation: u64,
    park_idx: usize,
    parked_at: Instant,
    bytes: u64,
    state: PageState,
}

/// Pure eviction policy: returns how many oldest pages (after dropping an
/// existing page for `document`) must be evicted to admit `bytes`, or `None`
/// when the snapshot alone exceeds the tab budget. Exposed for unit tests.
fn eviction_count(existing: &[(u64, u64)], document: u64, bytes: u64) -> Option<usize> {
    if bytes > MAX_TOTAL_BYTES {
        return None;
    }
    let kept: Vec<u64> = existing
        .iter()
        .filter(|(doc, _)| *doc != document)
        .map(|(_, size)| *size)
        .collect();
    let mut total = kept.iter().copied().fold(0u64, u64::saturating_add);
    let mut remaining = kept.len();
    let mut evict = 0usize;
    while remaining >= MAX_PAGES || total.saturating_add(bytes) > MAX_TOTAL_BYTES {
        total = total.saturating_sub(kept[evict]);
        evict += 1;
        remaining -= 1;
    }
    Some(evict)
}

impl Store {
    fn sizes(&self) -> Vec<(u64, u64)> {
        self.pages
            .iter()
            .map(|page| (page.document, page.bytes))
            .collect()
    }

    fn can_admit(&self, document: u64, bytes: u64) -> bool {
        eviction_count(&self.sizes(), document, bytes).is_some()
    }

    fn peek(&self, document: u64) -> Option<&CachedPage> {
        self.pages.iter().find(|page| page.document == document)
    }

    fn take(&mut self, document: u64) -> Option<CachedPage> {
        let index = self
            .pages
            .iter()
            .position(|page| page.document == document)?;
        self.pages.remove(index)
    }

    fn insert(&mut self, page: CachedPage) -> bool {
        let Some(evict) = eviction_count(&self.sizes(), page.document, page.bytes) else {
            return false;
        };
        self.pages.retain(|old| old.document != page.document);
        for _ in 0..evict {
            self.pages.pop_front();
        }
        self.pages.push_back(page);
        true
    }

    pub(super) fn retain_documents(&mut self, keep: &[u64], entry_count: usize) {
        self.pages
            .retain(|page| keep.contains(&page.document) && page.park_idx < entry_count);
    }

    fn remove_document(&mut self, document: u64) {
        let _ = self.take(document);
    }

    fn len(&self) -> usize {
        self.pages.len()
    }

    pub(super) fn clear(&mut self) {
        self.pages.clear();
    }

    pub(super) fn on_front_removed(&mut self) {
        let mut i = 0;
        while i < self.pages.len() {
            if self.pages[i].park_idx == 0 {
                self.pages.remove(i);
            } else {
                self.pages[i].park_idx -= 1;
                i += 1;
            }
        }
    }
}

struct PageState {
    generation: u64,
    title: String,
    url: Url,
    resolve_base_url: Url,
    raw_html: String,
    favicon: Option<RgbaImage>,
    tls_info: Option<String>,
    http_version: Option<ferrum_net::HttpVersion>,
    csp: Option<CspPolicy>,
    cross_origin_isolated: bool,
    js_profiling_allowed: bool,
    loaded_from_cache: bool,
    doc_committed_gen: Option<u64>,
    synced_parent_doc_gen: Option<u64>,
    allow_fullscreen: bool,
    permissions_policy: ferrum_js::fullscreen::PermissionsPolicy,
    navigation_started: Instant,
    navigation_network: Option<(ferrum_net::NetworkTiming, u16)>,
    document_method: String,
    /// True when the parked document's response carried `Cache-Control: no-store`.
    /// Such a document is never re-admitted to the cache after a restore.
    document_no_store: bool,
    http_referrer_policy: ferrum_net::ReferrerPolicy,
    http_embedder_policy: ferrum_net::EmbedderPolicy,
    frames: frames::Host,
    styles: Rc<HashMap<NodeId, ComputedStyle>>,
    stylesheets: Vec<(usize, Rc<Stylesheet>)>,
    external_stylesheets: Vec<(usize, Rc<Stylesheet>)>,
    preserved_mirror_css: HashMap<String, Rc<Stylesheet>>,
    images: HashMap<String, ImageResource>,
    images_layout_revision: u64,
    layout: Option<Rc<LayoutTree>>,
    js: Option<JsRuntime>,
    font_set: fonts::FontSet,
    image_queue: images::ImageQueue,
    image_animations: images::ImageAnimations,
    fetched_bg_urls: HashSet<String>,
    fetched_css_urls: HashSet<(NodeId, String)>,
    fetched_img_urls: HashSet<String>,
    preloaded_resources: HashMap<PreloadKey, PreloadedResource>,
    in_flight_preloads: HashMap<PreloadKey, Vec<(NodeId, HttpRequest)>>,
    preload_consumers: HashMap<PreloadKey, Vec<(HttpRequest, NetResourceKind)>>,
    preload_links: HashMap<NodeId, PreloadKey>,
    pending_link_events: VecDeque<(NodeId, &'static str, Option<PreloadKey>)>,
    last_link_scan: Option<ScanKey>,
    window_load_fired: bool,
    document_interactive: bool,
    ordered_scripts: VecDeque<PendingScript>,
    blocking_styles: Vec<(usize, NodeId)>,
    defer_scripts: VecDeque<(usize, NodeId)>,
    dynamic_ordered_scripts: std::collections::BTreeMap<usize, VecDeque<(usize, NodeId)>>,
    scripts_ready: HashMap<usize, ReadyScript>,
    next_script_seq: usize,
    dom_load_events_fired: bool,
    complete_state_announced: bool,
    next_dynamic_style_order: usize,
    pending_async_scripts: Vec<DeferredAsyncScript>,
    svg_cache: HashMap<ferrum_layout::SvgCacheKey, RgbaImage>,
    svg_cache_dark_mode: bool,
    svg_cache_fingerprints: HashMap<NodeId, u64>,
    svg_sprites: Rc<ferrum_image::svg::SvgSprites>,
    interaction: InteractionState,
    hovered_link: Option<String>,
    selecting_text: bool,
    sel_anchor_page: Option<(f32, f32)>,
    sel_rects: Vec<Rect>,
    selected_text: String,
    scroll_x: f32,
    scroll_y: f32,
    elem_scroll_x: HashMap<NodeId, f32>,
    elem_scroll_y: HashMap<NodeId, f32>,
    search_matches: Vec<SearchMatch>,
    active_match: Option<usize>,
    pending_fragment: Option<String>,
    needs_style_and_layout: bool,
    deferred_tick_work: bool,
    promoted_video_node: Option<NodeId>,
    layout_deferrable: bool,
    has_hover_rules: bool,
    has_fixed_bg: bool,
    hover_style_dirty: bool,
    hover_changed_nodes: Vec<NodeId>,
    wheel_retest_after: Option<Instant>,
    viewport_w: f32,
    viewport_h: f32,
    zoom: f32,
    dark_mode: bool,
    reduced_motion: bool,
    language: Language,
    js_enabled: bool,
    edited_field: Option<NodeId>,
}

fn stylesheet_estimated_bytes(sheet: &Stylesheet) -> u64 {
    let mut bytes = 256u64;
    for rule in &sheet.rules {
        bytes = bytes
            .saturating_add(128)
            .saturating_add((rule.selectors.len() as u64).saturating_mul(64));
        if let Some(media) = &rule.media_condition {
            bytes = bytes.saturating_add(media.len() as u64);
        }
        for decl in &rule.declarations {
            bytes = bytes
                .saturating_add(decl.property.len() as u64)
                .saturating_add(decl.value.len() as u64)
                .saturating_add(32);
        }
    }
    for face in &sheet.font_faces {
        bytes = bytes.saturating_add(face.family.len() as u64 + 64);
        for src in &face.sources {
            bytes = bytes.saturating_add(src.len() as u64 + 16);
        }
    }
    for import in &sheet.imports {
        bytes = bytes.saturating_add(import.len() as u64 + 16);
    }
    for rule in &sheet.import_rules {
        bytes = bytes.saturating_add(rule.url.len() as u64 + 64);
    }
    bytes
}

fn estimate_live_page_bytes(tab: &Tab) -> u64 {
    let mut bytes = 4096u64;
    bytes = bytes.saturating_add(tab.raw_html.len() as u64);
    bytes = bytes.saturating_add(tab.title.len() as u64);
    for sheet in tab
        .stylesheets
        .iter()
        .chain(tab.external_stylesheets.iter())
        .map(|(_, sheet)| sheet)
        .chain(tab.preserved_mirror_css.values())
    {
        bytes = bytes.saturating_add(stylesheet_estimated_bytes(sheet));
    }
    if let Some(favicon) = &tab.favicon {
        bytes = bytes.saturating_add(favicon.data.len() as u64);
    }
    bytes = bytes.saturating_add(tab.font_set.storage_bytes() as u64);
    bytes = bytes.saturating_add(tab.svg_sprites.storage_bytes() as u64);
    bytes = bytes.saturating_add(tab.image_queue.bytes as u64);
    bytes = bytes.saturating_add(tab.selected_text.len() as u64 + 64);
    bytes = bytes.saturating_add((tab.search_matches.len() as u64).saturating_mul(128));
    bytes = bytes.saturating_add((tab.net_logs.len() as u64).saturating_mul(192));
    for url in &tab.history {
        bytes = bytes.saturating_add(url.to_string().len() as u64 + 16);
    }
    for entry in &tab.entries {
        if let Some(state) = &entry.state {
            bytes = bytes.saturating_add(state.estimated_bytes() as u64 + 64);
        }
    }
    if let Some(js) = &tab.js {
        // Arena slots only cover fixed-size objects; scale up to approximate
        // property tables, strings and arrays without a full heap scan.
        let heap = js.heap_memory_stats();
        // Exact own-heap accounting covers object arenas, property tables,
        // tight strings/arrays, environments and ArrayBuffer/Canvas backing
        // stores. Workers and deferred buffers are included in `total_bytes`.
        bytes = bytes.saturating_add(heap.total_bytes);
        bytes = bytes.saturating_add((js.doc.nodes.len() as u64).saturating_mul(192));
        for surface in js.doc.canvas_surfaces.values() {
            bytes = bytes.saturating_add(surface.rgba.len() as u64);
        }
        for canvas in js.canvas2d_map.values() {
            bytes = bytes.saturating_add(canvas.surface.data.len() as u64);
        }
        bytes = bytes.saturating_add(js.fonts.storage_bytes() as u64);
        for gl in js.webgl_map.values() {
            bytes = bytes.saturating_add(gl.color_buffer.len() as u64);
            bytes = bytes.saturating_add((gl.depth_buffer.len() as u64).saturating_mul(4));
            for buffer in gl.buffers.values() {
                bytes = bytes.saturating_add(buffer.data.len() as u64);
            }
            for texture in gl.textures.values() {
                bytes = bytes.saturating_add(texture.rgba.len() as u64);
            }
            for renderbuffer in gl.renderbuffers.values() {
                bytes = bytes.saturating_add((renderbuffer.depth.len() as u64).saturating_mul(4));
            }
            for shader in gl.shaders.values() {
                bytes = bytes.saturating_add(
                    shader.source.len() as u64 + shader.info_log.len() as u64 + 512,
                );
            }
            for program in gl.programs.values() {
                bytes = bytes.saturating_add(program.info_log.len() as u64 + 1024);
            }
            bytes = bytes.saturating_add(
                ((gl.vaos.len() + gl.framebuffers.len()) as u64).saturating_mul(128),
            );
        }
    }
    bytes = bytes.saturating_add((tab.styles.len() as u64).saturating_mul(160));
    if let Some(layout) = &tab.layout {
        bytes = bytes.saturating_add((layout.node_bounds.len() as u64).saturating_mul(160));
    }
    for image in tab.images.values() {
        bytes = bytes.saturating_add(image.decoded_byte_len() as u64);
    }
    for image in tab.svg_cache.values() {
        bytes = bytes.saturating_add(image.data.len() as u64);
    }
    for resource in tab.preloaded_resources.values() {
        if let Some(response) = &resource.response {
            bytes = bytes.saturating_add(response.body.len() as u64);
        }
        if let Some(image) = &resource.decoded_image {
            bytes = bytes.saturating_add(image.decoded_byte_len() as u64);
        }
        if let Some(sheet) = &resource.stylesheet {
            bytes = bytes.saturating_add(stylesheet_estimated_bytes(sheet));
        }
    }
    bytes
}

impl Tab {
    fn tab_settled_for_cache(&self) -> bool {
        if self.worker.is_some()
            // A process-renderer document lives in a child process owned by
            // the host; replacing or killing it discards this runtime, so it
            // can never be restored from the in-process cache.
            || self.http.renderer.is_some()
            || self.frames.context.is_some()
            || self.frames.is_visual_mirror
            || self.frames.child_tabs().next().is_some()
            || self.opened_by_script
            || self.opener.is_some()
            || self.named_opener.is_some()
            || !self.popup_aliases.is_empty()
            || !self.popup_alias_origins.is_empty()
            || self.popup_sandbox.is_some()
        {
            return false;
        }
        if self.url.opaque.is_some() || !matches!(self.url.scheme.as_str(), "http" | "https") {
            return false;
        }
        if !self.document_method.eq_ignore_ascii_case("GET")
            || self.document_no_store
            || self
                .entries
                .get(self.history_idx)
                .is_some_and(|entry| !entry.method.eq_ignore_ascii_case("GET"))
        {
            return false;
        }
        if self.doc_committed_gen != Some(self.nav_generation) {
            return false;
        }
        let Some(js) = &self.js else {
            return false;
        };
        if !js.bfcache_eligible() {
            return false;
        }
        if self.is_loading()
            || !self.window_load_fired
            || self.deferred_tick_work
            || self.pending_requests != 0
            || self.pending_css_requests != 0
            || self.pending_preload_requests != 0
            || self.active_downloads != 0
            || self.queue.holding()
            || !self.ordered_scripts.is_empty()
            || !self.blocking_styles.is_empty()
            || !self.defer_scripts.is_empty()
            || !self.dynamic_ordered_scripts.is_empty()
            || !self.pending_async_scripts.is_empty()
            || self.select_popup.is_some()
            || !self.owned_popup_ids.is_empty()
            || !self.pending_open_tabs.is_empty()
            || !self.pending_popup_ops.is_empty()
            || !self.pending_popup_messages.is_empty()
            || self.press_target.is_some()
            || self.active_range.is_some()
            || self.mouse_buttons_mask != 0
            || !self.pending_passive_wheel.is_empty()
            || !self.image_animations.is_empty()
        {
            return false;
        }
        true
    }

    pub(super) fn bfcache_eligible(&self) -> bool {
        self.tab_settled_for_cache()
    }

    /// Dispatches `pagehide`/`pageshow` to this document and to every hosted
    /// child frame document. Frames themselves are never page-cached, but
    /// their documents still receive the standard lifecycle events.
    ///
    /// Each document has its own `pagehide_emitted_gen` guard, so a frame that
    /// already received `pagehide` for its current document generation (from
    /// the parent walk or its own failed eligibility) is not notified twice.
    ///
    /// The browsing-context name is captured *after* the handler runs: a
    /// `pagehide`/`pageshow` listener may have renamed the window, and the
    /// next document (or a restored cached document) must initialize from the
    /// current name, not the stale pre-dispatch value.
    fn dispatch_page_event(&mut self, event_type: &str, persisted: bool) {
        if let Some(js) = &mut self.js {
            // Lifecycle handlers may call into same-origin child frames
            // (`iframe.contentWindow.init()`), which requires the live child
            // links that only exist while `with_children` holds the child
            // runtimes.
            self.frames.with_children(js, |js| {
                js.dispatch_page_transition_event(event_type, persisted);
            });
        }
        self.capture_window_name_from_js();
        for child in self.frames.child_tabs_mut() {
            if event_type == "pagehide" {
                child.emit_pagehide(persisted);
            } else {
                child.dispatch_page_event(event_type, persisted);
            }
        }
    }

    /// Emits `pagehide` at most once per document generation. Normal unloads
    /// call this with `persisted=false`; a successful park emits `true`.
    /// The only exception is an explicit refusal after a persisted `pagehide`
    /// (see `refuse_cached_pagehide`), which notifies the same document a
    /// second time with `persisted=false`.
    pub(super) fn emit_pagehide(&mut self, persisted: bool) {
        if self.js.is_none() || self.pagehide_emitted_gen == Some(self.nav_generation) {
            return;
        }
        self.pagehide_emitted_gen = Some(self.nav_generation);
        self.dispatch_page_event("pagehide", persisted);
    }

    /// Notifies the page after a persisted `pagehide` that admission was
    /// refused, overriding the once-per-generation guard for this document
    /// (and any child frame that already got the persisted event) so it learns
    /// the unload is not cached. Child frames that never got a pagehide must
    /// still receive the single `persisted=false` event.
    fn refuse_cached_pagehide(&mut self) {
        if let Some(js) = &mut self.js {
            self.frames.with_children(js, |js| {
                js.dispatch_page_transition_event("pagehide", false);
            });
        }
        // The fallback unload handler runs outside `dispatch_page_event`;
        // capture a name it may have changed before the runtime is dropped.
        self.capture_window_name_from_js();
        for child in self.frames.child_tabs_mut() {
            if child.pagehide_emitted_gen == Some(child.nav_generation) {
                child.refuse_cached_pagehide();
            } else {
                child.emit_pagehide(false);
            }
        }
    }

    pub(super) fn capture_window_name_from_js(&mut self) {
        if self.frames.context.is_some() {
            return;
        }
        if let Some(js) = &self.js {
            let cur_name = ferrum_js::frames::window_name(js);
            self.window_name = (!cur_name.is_empty()).then_some(cur_name);
        }
        // The current history record mirrors the browsing-context name so a
        // later cached restore and the history entry agree with `Tab.window_name`.
        let window_name = self.window_name.clone();
        if let Some(entry) = self.entries.get_mut(self.history_idx) {
            entry.window_name = window_name;
        }
    }

    fn take_page_state(&mut self) -> PageState {
        PageState {
            generation: self.nav_generation,
            title: self.title.clone(),
            url: self.url.clone(),
            resolve_base_url: self.resolve_base_url.clone(),
            raw_html: std::mem::take(&mut self.raw_html),
            favicon: self.favicon.take(),
            tls_info: self.tls_info.take(),
            http_version: self.http_version.take(),
            csp: self.csp.take(),
            cross_origin_isolated: self.cross_origin_isolated,
            js_profiling_allowed: self.js_profiling_allowed,
            loaded_from_cache: self.loaded_from_cache,
            doc_committed_gen: self.doc_committed_gen,
            synced_parent_doc_gen: self.synced_parent_doc_gen,
            allow_fullscreen: self.allow_fullscreen,
            permissions_policy: std::mem::take(&mut self.permissions_policy),
            navigation_started: self.navigation_started,
            navigation_network: self.navigation_network,
            document_method: self.document_method.clone(),
            document_no_store: self.document_no_store,
            http_referrer_policy: self.http.referrer_policy,
            http_embedder_policy: self.http.embedder_policy,
            frames: std::mem::take(&mut self.frames),
            styles: std::mem::take(&mut self.styles),
            stylesheets: std::mem::take(&mut self.stylesheets),
            external_stylesheets: std::mem::take(&mut self.external_stylesheets),
            preserved_mirror_css: std::mem::take(&mut self.preserved_mirror_css),
            images: std::mem::take(&mut self.images),
            images_layout_revision: self.images_layout_revision,
            layout: self.layout.take(),
            js: self.js.take(),
            font_set: std::mem::take(&mut self.font_set),
            image_queue: std::mem::take(&mut self.image_queue),
            image_animations: std::mem::take(&mut self.image_animations),
            fetched_bg_urls: std::mem::take(&mut self.fetched_bg_urls),
            fetched_css_urls: std::mem::take(&mut self.fetched_css_urls),
            fetched_img_urls: std::mem::take(&mut self.fetched_img_urls),
            preloaded_resources: std::mem::take(&mut self.preloaded_resources),
            in_flight_preloads: std::mem::take(&mut self.in_flight_preloads),
            preload_consumers: std::mem::take(&mut self.preload_consumers),
            preload_links: std::mem::take(&mut self.preload_links),
            pending_link_events: std::mem::take(&mut self.pending_link_events),
            last_link_scan: self.last_link_scan,
            window_load_fired: self.window_load_fired,
            document_interactive: self.document_interactive,
            ordered_scripts: std::mem::take(&mut self.ordered_scripts),
            blocking_styles: std::mem::take(&mut self.blocking_styles),
            defer_scripts: std::mem::take(&mut self.defer_scripts),
            dynamic_ordered_scripts: std::mem::take(&mut self.dynamic_ordered_scripts),
            scripts_ready: std::mem::take(&mut self.scripts_ready),
            next_script_seq: self.next_script_seq,
            dom_load_events_fired: self.dom_load_events_fired,
            complete_state_announced: self.complete_state_announced,
            next_dynamic_style_order: self.next_dynamic_style_order,
            pending_async_scripts: std::mem::take(&mut self.pending_async_scripts),
            svg_cache: std::mem::take(&mut self.svg_cache),
            svg_cache_dark_mode: self.svg_cache_dark_mode,
            svg_cache_fingerprints: std::mem::take(&mut self.svg_cache_fingerprints),
            svg_sprites: std::mem::take(&mut self.svg_sprites),
            interaction: std::mem::take(&mut self.interaction),
            hovered_link: self.hovered_link.take(),
            selecting_text: self.selecting_text,
            sel_anchor_page: self.sel_anchor_page,
            sel_rects: std::mem::take(&mut self.sel_rects),
            selected_text: std::mem::take(&mut self.selected_text),
            scroll_x: self.scroll_x / self.zoom.max(0.01),
            scroll_y: self.scroll_y / self.zoom.max(0.01),
            elem_scroll_x: std::mem::take(&mut self.elem_scroll_x),
            elem_scroll_y: std::mem::take(&mut self.elem_scroll_y),
            search_matches: std::mem::take(&mut self.search_matches),
            active_match: self.active_match,
            pending_fragment: self.pending_fragment.take(),
            needs_style_and_layout: self.needs_style_and_layout,
            deferred_tick_work: self.deferred_tick_work,
            promoted_video_node: self.promoted_video_node,
            layout_deferrable: self.layout_deferrable,
            has_hover_rules: self.has_hover_rules,
            has_fixed_bg: self.has_fixed_bg,
            hover_style_dirty: self.hover_style_dirty,
            hover_changed_nodes: std::mem::take(&mut self.hover_changed_nodes),
            wheel_retest_after: self.wheel_retest_after,
            viewport_w: self.viewport_w,
            viewport_h: self.viewport_h,
            zoom: self.zoom,
            dark_mode: self.dark_mode,
            reduced_motion: self.reduced_motion,
            language: self.language,
            js_enabled: self.js_enabled,
            edited_field: self.edited_field,
        }
    }

    fn replace_page_state(&mut self, state: PageState, layout_changed: bool) {
        self.title = state.title;
        self.url = state.url;
        self.resolve_base_url = state.resolve_base_url;
        self.raw_html = state.raw_html;
        self.favicon = state.favicon;
        self.tls_info = state.tls_info;
        self.http_version = state.http_version;
        self.csp = state.csp;
        self.cross_origin_isolated = state.cross_origin_isolated;
        self.js_profiling_allowed = state.js_profiling_allowed;
        self.loaded_from_cache = state.loaded_from_cache;
        self.doc_committed_gen = state.doc_committed_gen;
        self.synced_parent_doc_gen = state.synced_parent_doc_gen;
        self.allow_fullscreen = state.allow_fullscreen;
        self.permissions_policy = state.permissions_policy;
        self.navigation_started = state.navigation_started;
        self.navigation_network = state.navigation_network;
        self.document_method = state.document_method;
        self.document_no_store = state.document_no_store;
        // Eligible documents are never about:blank popups, so creator
        // metadata cannot belong to a cached page.
        self.creator_base_url = None;
        self.creator_origin = None;
        self.http.referrer_policy = state.http_referrer_policy;
        self.http.embedder_policy = state.http_embedder_policy;
        self.frames = state.frames;
        self.styles = state.styles;
        self.stylesheets = state.stylesheets;
        self.external_stylesheets = state.external_stylesheets;
        self.preserved_mirror_css = state.preserved_mirror_css;
        self.images = state.images;
        self.images_layout_revision = state.images_layout_revision;
        self.layout = state.layout;
        self.js = state.js;
        self.font_set = state.font_set;
        self.image_queue = state.image_queue;
        self.image_animations = state.image_animations;
        self.fetched_bg_urls = state.fetched_bg_urls;
        self.fetched_css_urls = state.fetched_css_urls;
        self.fetched_img_urls = state.fetched_img_urls;
        self.preloaded_resources = state.preloaded_resources;
        self.in_flight_preloads = state.in_flight_preloads;
        self.preload_consumers = state.preload_consumers;
        self.preload_links = state.preload_links;
        self.pending_link_events = state.pending_link_events;
        self.last_link_scan = state.last_link_scan;
        self.window_load_fired = state.window_load_fired;
        self.document_interactive = state.document_interactive;
        self.ordered_scripts = state.ordered_scripts;
        self.blocking_styles = state.blocking_styles;
        self.defer_scripts = state.defer_scripts;
        self.dynamic_ordered_scripts = state.dynamic_ordered_scripts;
        self.scripts_ready = state.scripts_ready;
        self.next_script_seq = state.next_script_seq;
        self.dom_load_events_fired = state.dom_load_events_fired;
        self.complete_state_announced = state.complete_state_announced;
        self.next_dynamic_style_order = state.next_dynamic_style_order;
        self.pending_async_scripts = state.pending_async_scripts;
        self.svg_cache = state.svg_cache;
        self.svg_cache_dark_mode = state.svg_cache_dark_mode;
        self.svg_cache_fingerprints = state.svg_cache_fingerprints;
        self.svg_sprites = state.svg_sprites;
        self.interaction = state.interaction;
        self.hovered_link = state.hovered_link;
        self.selecting_text = state.selecting_text;
        self.sel_anchor_page = state.sel_anchor_page;
        self.sel_rects = state.sel_rects;
        self.selected_text = state.selected_text;
        self.scroll_x = state.scroll_x * self.zoom;
        self.scroll_y = state.scroll_y * self.zoom;
        self.elem_scroll_x = state.elem_scroll_x;
        self.elem_scroll_y = state.elem_scroll_y;
        self.search_matches = state.search_matches;
        self.active_match = state.active_match;
        self.pending_fragment = state.pending_fragment;
        self.needs_style_and_layout = state.needs_style_and_layout || layout_changed;
        self.deferred_tick_work = state.deferred_tick_work;
        self.promoted_video_node = state.promoted_video_node;
        self.layout_deferrable = if layout_changed {
            false
        } else {
            state.layout_deferrable
        };
        self.has_hover_rules = state.has_hover_rules;
        self.has_fixed_bg = state.has_fixed_bg;
        self.hover_style_dirty = state.hover_style_dirty;
        self.hover_changed_nodes = state.hover_changed_nodes;
        self.wheel_retest_after = state.wheel_retest_after;
        self.edited_field = state.edited_field;
        // Viewport, zoom, theme, reduced motion, language and scripting switch
        // are tab-level settings. Keep their current values; restore_cached_page
        // propagates any difference into the restored runtime.
        let _ = (
            state.viewport_w,
            state.viewport_h,
            state.zoom,
            state.dark_mode,
            state.reduced_motion,
            state.language,
            state.js_enabled,
        );
        self.pointer = pointer::Pointer::default();
        self.press_target = None;
        self.active_range = None;
        self.mouse_buttons_mask = 0;
        self.select_popup = None;
        self.popup_click_consumed = false;
        self.popup_open_origin = None;
        self.suppress_char = false;
        self.inspected_node = None;
        self.context_reply = None;
        self.preferences_pending = false;
        self.pending_passive_wheel.clear();
        self.video_only_nodes.clear();
        self.smooth_scroll.cancel();
        self.retained_scroll_bufs.clear();
        self.last_paint_damage = TabPaintDamage::default();
        self.paint_epoch = self.paint_epoch.wrapping_add(1).max(1);
        self.needs_repaint = true;
    }

    /// Parks the current document if it is safe and eligible. Returns true
    /// when the snapshot was admitted to the per-tab cache.
    pub(super) fn park_current_page(&mut self) -> bool {
        // A queued coalesced `scroll` event is a pending notification, not
        // background work: dispatch it before parking so the page does not
        // get parked with an undelivered scroll listener notification.
        // This flush is intentionally performed BEFORE the eligibility check:
        // its listeners can add background work (timers, fetch, storage), and
        // the eligibility test below must observe that work and refuse the
        // park.
        if let Some(js) = &mut self.js
            && js.has_pending_scroll_events()
        {
            js.flush_scroll_events();
        }
        // A hover pointer move can leave `:hover` styles pending until the
        // next layout/paint pass. The snapshot must contain the current hover
        // state, so flush it before capturing the document (and before the
        // eligibility check, whose listeners may invalidate the page too).
        if self.hover_style_dirty && !self.needs_style_and_layout {
            self.apply_hover_styles();
        }
        if !self.bfcache_eligible() {
            return false;
        }
        let bytes = estimate_live_page_bytes(self);
        let document = self
            .entries
            .get(self.history_idx)
            .map_or(self.nav_generation, |entry| entry.document);
        let document = if document == 0 {
            self.nav_generation
        } else {
            document
        };
        if !self.bfcache.can_admit(document, bytes) {
            return false;
        }
        if let Some(js) = &mut self.js {
            // Active fullscreen already failed eligibility; clearing here also
            // drops transient user activation so a restored page cannot
            // request fullscreen again without a fresh host gesture.
            js.clear_fullscreen_state();
        }
        self.emit_pagehide(true);
        if !self.bfcache_eligible() {
            // The pagehide handler introduced work (for example fetch(),
            // WebSocket, storage or observer work) that makes the page unsafe
            // to cache. Explicitly notify the page that this unload is not
            // persisted instead of silently keeping the earlier claim.
            self.refuse_cached_pagehide();
            return false;
        }
        // pagehide listeners may allocate and retain memory (for example
        // ArrayBuffers or canvas backing stores) that the pre-dispatch
        // estimate never saw. Recompute the snapshot size and enforce the
        // byte budget again before admitting the page.
        let bytes = estimate_live_page_bytes(self);
        if !self.bfcache.can_admit(document, bytes) {
            self.refuse_cached_pagehide();
            return false;
        }
        let generation = self.nav_generation;
        let park_idx = self.history_idx;
        let state = self.take_page_state();
        self.bfcache.insert(CachedPage {
            document,
            generation,
            park_idx,
            parked_at: Instant::now(),
            bytes,
            state,
        })
    }

    /// Clears page runtime after parking or discarding the outgoing document,
    /// keeping tab-level history and settings untouched.
    pub(super) fn reset_page_after_leave(&mut self) {
        // A previous document must not run timers or queue another navigation
        // while the next response is in flight. Preserve the browsing-context
        // `window.name` before dropping the outgoing runtime.
        if !self.frames.is_visual_mirror
            && let Some(rt) = self.js.as_ref()
            && let Some(ctx) = self.frames.context.as_mut()
        {
            ctx.frame_name = ferrum_js::frames::window_name(rt);
        }
        self.fetch_generation = self.fetch_generation.wrapping_add(1);
        self.pending_requests = 0;
        self.pending_css_requests = 0;
        self.pending_preload_requests = 0;
        self.active_downloads = 0;
        self.loading = Arc::new(());
        self.queue.clear();
        self.blocking_styles.clear();
        self.ordered_scripts.clear();
        self.defer_scripts.clear();
        self.dynamic_ordered_scripts.clear();
        self.scripts_ready.clear();
        self.next_script_seq = 1;
        self.retire_all_children_telemetry();
        self.retained_child_long_tasks.clear();
        if self.frames.context.is_none() {
            self.owned_popup_ids.clear();
        }
        self.js = None;
        let frame_owner_scope = self.resource_cache_scope;
        self.frames.reset(frame_owner_scope);
        self.raw_html.clear();
        self.cancel_pointer_drag();
        self.select_popup = None;
        self.context_reply = None;
        self.preferences_pending = false;
        self.favicon = None;
        self.font_set = fonts::FontSet::default();
        self.reset_or_preserve_net_logs_on_nav();
        self.external_stylesheets.clear();
        self.stylesheets.clear();
        self.preserved_mirror_css.clear();
        self.preloaded_resources.clear();
        self.in_flight_preloads.clear();
        self.preload_consumers.clear();
        self.preload_links.clear();
        self.pending_link_events.clear();
        self.last_link_scan = None;
        self.has_hover_rules = false;
        self.has_fixed_bg = false;
        self.hover_style_dirty = false;
        self.hover_changed_nodes.clear();
        self.wheel_retest_after = None;
        self.video_only_nodes.clear();
        self.deferred_tick_work = false;
        self.promoted_video_node = None;
        self.last_full_layout_at = None;
        self.last_full_js_tick_at = None;
        self.last_js_tick_at = None;
        self.last_js_tick_cost = std::time::Duration::ZERO;
        self.layout_deferrable = false;
        self.pending_passive_wheel.clear();
        self.smooth_scroll.cancel();
        self.bump_paint_epoch();
        self.styles = Rc::default();
        self.images_layout_revision = self.images_layout_revision.wrapping_add(1);
        self.images.clear();
        self.image_queue = Default::default();
        self.image_animations.clear();
        self.svg_sprites = Default::default();
        self.svg_cache.clear();
        self.svg_cache_fingerprints.clear();
        self.svg_cache_dark_mode = self.dark_mode;
        self.layout = None;
        self.hovered_link = None;
        self.inspected_node = None;
        self.tls_info = None;
        self.http_version = None;
        self.csp = None;
        self.cross_origin_isolated = false;
        self.js_profiling_allowed = false;
        self.allow_fullscreen = true;
        self.permissions_policy = Default::default();
        self.http.referrer_policy = ferrum_net::ReferrerPolicy::default();
        self.http.embedder_policy = ferrum_net::EmbedderPolicy::default();
        self.loaded_from_cache = false;
        self.clear_selection();
        self.interaction = InteractionState::default();
        self.pointer = pointer::Pointer::default();
        self.scroll_x = 0.0;
        self.scroll_y = 0.0;
        self.elem_scroll_x.clear();
        self.elem_scroll_y.clear();
        self.search_matches.clear();
        self.active_match = None;
        self.pending_fragment = None;
        self.mouse_buttons_mask = 0;
        self.press_target = None;
        self.active_range = None;
        self.popup_click_consumed = false;
        self.popup_open_origin = None;
        self.suppress_char = false;
        self.edited_field = None;
        self.selecting_text = false;
        self.sel_anchor_page = None;
        self.sel_rects.clear();
        self.selected_text.clear();
        self.fetched_bg_urls.clear();
        self.fetched_css_urls.clear();
        self.fetched_img_urls.clear();
        self.window_load_fired = false;
        self.document_interactive = false;
        self.dom_load_events_fired = false;
        self.complete_state_announced = false;
        self.pending_async_scripts.clear();
        self.next_dynamic_style_order = 10_000;
        self.creator_base_url = None;
        self.creator_origin = None;
        self.pending_open_tabs.clear();
        self.pending_popup_ops.clear();
        self.pending_popup_messages.clear();
        self.doc_committed_gen = None;
        self.synced_parent_doc_gen = None;
        self.pagehide_emitted_gen = None;
        self.restored_from_bfcache = false;
        self.needs_style_and_layout = true;
        self.needs_repaint = true;
    }

    fn restore_cached_page(&mut self, cached: CachedPage, target_idx: usize) -> bool {
        if target_idx >= self.entries.len() || target_idx >= self.history.len() {
            return false;
        }
        let CachedPage {
            document,
            generation,
            park_idx,
            parked_at,
            bytes: _,
            state,
        } = cached;
        let generation = generation.max(state.generation);
        let viewport_changed = state.viewport_w != self.viewport_w
            || state.viewport_h != self.viewport_h
            || state.zoom != self.zoom;
        let dark_changed = state.dark_mode != self.dark_mode;
        let reduced_changed = state.reduced_motion != self.reduced_motion;
        let language_changed = state.language != self.language;
        let js_switch_changed = state.js_enabled != self.js_enabled;
        let layout_changed = viewport_changed
            || dark_changed
            || reduced_changed
            || language_changed
            || js_switch_changed;
        let paused = Instant::now().saturating_duration_since(parked_at);
        let next = self
            .nav_generation
            .max(generation)
            .max(document)
            .wrapping_add(1)
            .max(1);
        self.next_document_generation = self.next_document_generation.max(next);
        self.nav_generation = generation;
        self.history_idx = target_idx;
        self.replace_page_state(state, layout_changed);
        if dark_changed {
            self.svg_cache.clear();
            self.svg_cache_fingerprints.clear();
            self.svg_cache_dark_mode = self.dark_mode;
        }
        self.doc_committed_gen = Some(generation);
        self.pagehide_emitted_gen = None;
        self.restored_from_bfcache = true;
        self.restore_scroll = None;
        if let Some(js) = &mut self.js {
            js.bfcache_resume_clock(paused);
            js.set_gpu_video_overlay(self.gpu_video_overlay_enabled);
            // A fullscreen stack never enters the cache; clear defensively so
            // a restored realm can never auto-enter fullscreen without a new
            // host-delivered user gesture.
            js.clear_fullscreen_state();
            if viewport_changed || dark_changed {
                js.resize_viewport(
                    (self.viewport_w / self.zoom, self.viewport_h / self.zoom),
                    self.dark_mode,
                );
                if viewport_changed {
                    let _ = ferrum_js::dispatch_dom_event(
                        js,
                        None,
                        ferrum_js::DomEventInit {
                            event_type: String::from("resize"),
                            bubbles: false,
                            ..Default::default()
                        },
                    );
                }
            }
            if reduced_changed {
                let _ = js.set_reduced_motion(self.reduced_motion);
            }
            if language_changed {
                js.set_languages(self.language.navigator_languages());
            }
            // `window.name` belongs to the browsing context, not the document:
            // keep the name written by the page that was active just before
            // this restore and publish it into the restored realm.
            let name = self.window_name.clone().unwrap_or_default();
            ferrum_js::frames::set_window_name(js, &name);
            js.update_visibility(self.page_visible, self.page_focused);
        }
        // History metadata (URL, state, cursor, scroll) is published before
        // `pageshow(persisted=true)`; the sibling-entry traversal events
        // (`popstate`/`hashchange`) must follow `pageshow`, matching the
        // documented browser order, so they are queued here and dispatched
        // after the lifecycle event below.
        let pending_traversal = self.restore_bfcache_history(target_idx, park_idx);
        if self.needs_style_and_layout {
            // The cached layout tree was computed for the parked viewport/theme
            // and the document is rebuilt below. Carry the requested offset
            // through ensure_layout_inner() so it is clamped against the rebuilt
            // layout instead of the stale snapshot layout.
            if self.restore_scroll.is_none() && self.pending_fragment.is_none() {
                self.restore_scroll = Some((self.scroll_x / self.zoom, self.scroll_y / self.zoom));
            }
        } else {
            self.clamp_scroll();
        }
        if let Some(js) = &mut self.js {
            let pos = (self.scroll_x / self.zoom, self.scroll_y / self.zoom);
            if js.scroll_pos != pos {
                js.scroll_pos = pos;
                super::view::notify(js, None);
            }
        }
        self.dispatch_page_event("pageshow", true);
        if let Some(pending) = &pending_traversal {
            if let Some(js) = &mut self.js {
                js.dispatch_traversal_events(pending);
            }
            self.capture_window_name_from_js();
        }
        if let Some(js) = &self.js
            && js.dom_mutated
        {
            self.needs_style_and_layout = true;
            self.layout_deferrable = false;
        }
        self.needs_repaint = true;
        true
    }

    /// Returns a fresh never-reused document generation. Normal navigation
    /// keeps the historical `nav_generation + 1` sequence; after a cached
    /// document restore the high-water mark prevents colliding with any
    /// generation still referenced by history or parked snapshots.
    pub(super) fn allocate_nav_generation(&mut self) -> u64 {
        let sequential = self.nav_generation.wrapping_add(1).max(1);
        let generation = if self.next_document_generation == 0 {
            sequential
        } else {
            self.next_document_generation.max(sequential)
        };
        self.next_document_generation = generation.wrapping_add(1).max(1);
        generation
    }

    /// Drops a parked snapshot whose document is being reloaded or replaced.
    pub(super) fn discard_cached_document(&mut self, document: u64) {
        self.bfcache.remove_document(document);
    }

    /// Drops every parked snapshot for this tab (used by reload).
    pub(super) fn clear_page_cache(&mut self) {
        self.bfcache.clear();
    }

    /// Number of parked documents in this tab's page cache (test/diagnostics).
    pub fn bfcache_page_count(&self) -> usize {
        self.bfcache.len()
    }

    /// Estimated snapshot size used by the page-cache byte budget
    /// (diagnostics/tests).
    pub fn bfcache_estimated_bytes(&self) -> u64 {
        estimate_live_page_bytes(self)
    }

    /// Whether the active document was restored from the page cache rather
    /// than fetched or served from the HTTP cache.
    pub fn restored_from_bfcache(&self) -> bool {
        self.restored_from_bfcache
    }

    /// Restores a parked document entry for a cross-document history step.
    /// Returns false without touching the tab when no cached page exists or
    /// the snapshot no longer matches the tab's scripting policy.
    pub(super) fn try_restore_from_bfcache(
        &mut self,
        idx: usize,
        _storage: &mut BrowserStorage,
    ) -> bool {
        if idx >= self.entries.len() || idx >= self.history.len() {
            return false;
        }
        let target_doc = self.entries[idx].document;
        if target_doc == 0 {
            return false;
        }
        let Some(cached) = self.bfcache.peek(target_doc) else {
            return false;
        };
        if cached.state.js_enabled != self.js_enabled {
            // Validate before removing the snapshot so a scripting toggle
            // leaves the cache intact for the matching configuration.
            return false;
        }
        let Some(cached) = self.bfcache.take(target_doc) else {
            return false;
        };
        self.capture_window_name_from_js();
        if self.js.is_some() {
            let _ = self.park_current_page();
            if self.js.is_some() {
                self.emit_pagehide(false);
            }
        }
        self.reset_page_after_leave();
        self.history_idx = idx;
        self.restore_cached_page(cached, idx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_budget_refuses_oversized_and_evicts_oldest_to_fit() {
        assert_eq!(eviction_count(&[], 1, MAX_TOTAL_BYTES + 1), None);
        assert_eq!(eviction_count(&[], 1, MAX_TOTAL_BYTES), Some(0));
        // Two-page cap: a third document evicts the oldest page.
        let two = [(10, 1000), (11, 1000)];
        assert_eq!(eviction_count(&two, 12, 1000), Some(1));
        // Re-parking an existing document does not count it twice.
        assert_eq!(eviction_count(&two, 11, 1000), Some(0));
        // Aggregate byte cap evicts the oldest entry before admitting the new one.
        let big = MAX_TOTAL_BYTES / 2 + 1;
        let pages = [(10, big), (11, 1024)];
        assert_eq!(eviction_count(&pages, 12, big), Some(1));
        assert!(MAX_PAGES >= 2);
    }

    #[test]
    fn parking_flushes_pending_hover_style_into_the_snapshot() {
        let mut storage = BrowserStorage::in_memory();
        let install_url = Url::parse("about:blank").unwrap();
        let page_url = Url::parse("https://example.test/bfcache-hover").unwrap();
        let html = r#"<!doctype html><head><style>
            body{margin:0}
            #box{width:80px;height:40px;background:rgb(0, 0, 255)}
            #box:hover{background:rgb(255, 0, 0)}
        </style></head><body><div id="box"></div></body>"#;
        let mut tab = Tab::empty(1, install_url.clone(), HttpClient::new(), &storage, 320., 160.);
        tab.install_html_document(install_url, html.into(), None, None, &mut storage);
        let mut fonts = FontSystem::new();
        for _ in 0..3 {
            tab.tick(&mut storage);
        }
        tab.ensure_layout(&mut fonts);
        assert!(!tab.needs_style_and_layout, "setup must finish layout first");
        let box_id = tab.doc().unwrap().get_element_by_id("box").unwrap();
        assert_eq!(
            tab.styles[&box_id].background_color,
            ferrum_css::CssColor::rgb(0, 0, 255),
            "setup must start from the non-hover background"
        );
        // Simulate a pending :hover change that has not been applied yet.
        tab.interaction.hovered.insert(box_id);
        tab.hover_changed_nodes.push(box_id);
        tab.hover_style_dirty = true;
        tab.url = page_url.clone();
        tab.resolve_base_url = page_url;
        tab.nav_generation = 1;
        tab.doc_committed_gen = Some(1);
        tab.window_load_fired = true;
        tab.deferred_tick_work = false;
        tab.queue.clear();
        tab.pending_requests = 0;
        tab.pending_css_requests = 0;
        tab.pending_preload_requests = 0;
        tab.active_downloads = 0;
        assert!(tab.layout.is_some());
        assert!(tab.park_current_page(), "settled hover page must be parkable");
        let cached = tab.bfcache.peek(1).expect("page must be parked");
        let snapped = cached.state.styles.get(&box_id).expect("box style snapshot");
        assert_eq!(
            snapped.background_color,
            ferrum_css::CssColor::rgb(255, 0, 0),
            "parking must flush pending hover styles before taking the snapshot"
        );
        assert!(!cached.state.hover_style_dirty);
    }

    #[test]
    fn window_name_capture_keeps_history_entry_and_document_in_sync() {
        let mut storage = BrowserStorage::in_memory();
        let install_url = Url::parse("about:blank").unwrap();
        let page_url = Url::parse("https://example.test/bfcache-name").unwrap();
        let mut tab = Tab::empty(1, install_url.clone(), HttpClient::new(), &storage, 320., 200.);
        tab.install_html_document(
            install_url,
            "<!doctype html><head><title>name</title></head><body><div id=\"n\"></div></body>".into(),
            None,
            None,
            &mut storage,
        );
        for _ in 0..3 {
            tab.tick(&mut storage);
        }
        tab.navigation_entry(&page_url, true, false);
        let doc_name = tab
            .js
            .as_mut()
            .unwrap()
            .eval_script("window.name = 'entry-name'; window.name;")
            .unwrap();
        assert_eq!(
            tab.js.as_mut().unwrap().val_to_string(&doc_name),
            "entry-name"
        );
        tab.capture_window_name_from_js();
        assert_eq!(tab.window_name.as_deref(), Some("entry-name"));
        assert_eq!(
            tab.entries[tab.history_idx].window_name.as_deref(),
            Some("entry-name"),
            "history entry record must match the browsing-context name"
        );
        assert_eq!(
            ferrum_js::frames::window_name(tab.js.as_ref().unwrap()),
            "entry-name",
            "document window.name must match the host field and history record"
        );
    }
}
