//! Conservative back/forward page cache for the in-process Tab and the
//! worker-thread renderer. The whole document runtime (DOM, JS heap, styles,
//! layout, images, fonts, frames and view state) is parked and restored as
//! one snapshot; no network, parser, cascade or layout runs on restore.
//! Cross-process renderers keep their own process-per-document model and are
//! not served from this cache.
use super::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

/// At most two parked documents per tab. Entries belong to this Tab only and
/// are never shared between tabs or browsing contexts.
const MAX_PAGES: usize = 2;
/// Conservative total accounting cap; exceed it and the oldest entry is
/// evicted before the new snapshot is admitted.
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

impl Store {
    fn contains(&self, document: u64) -> bool {
        self.pages.iter().any(|page| page.document == document)
    }

    fn take(&mut self, document: u64) -> Option<CachedPage> {
        let index = self
            .pages
            .iter()
            .position(|page| page.document == document)?;
        self.pages.remove(index)
    }

    fn total_bytes(&self) -> u64 {
        self.pages
            .iter()
            .fold(0u64, |sum, page| sum.saturating_add(page.bytes))
    }

    fn insert(&mut self, page: CachedPage) -> bool {
        if page.bytes > MAX_TOTAL_BYTES {
            return false;
        }
        self.pages.retain(|old| old.document != page.document);
        while !self.pages.is_empty()
            && (self.pages.len() >= MAX_PAGES
                || self
                    .total_bytes()
                    .saturating_add(page.bytes)
                    > MAX_TOTAL_BYTES)
        {
            self.pages.pop_front();
        }
        self.pages.push_back(page);
        true
    }

    pub(super) fn retain_documents(&mut self, keep: &[u64]) {
        self.pages.retain(|page| keep.contains(&page.document));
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
    window_name: Option<String>,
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
    last_link_scan_gen: u64,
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
}

fn estimate_live_page_bytes(tab: &Tab) -> u64 {
    let mut bytes = 4096u64;
    bytes = bytes.saturating_add(tab.raw_html.len() as u64);
    bytes = bytes.saturating_add(tab.title.len() as u64);
    if let Some(js) = &tab.js {
        // Arena slots only cover fixed-size objects; scale up to approximate
        // property tables, strings and arrays without a full heap scan.
        bytes = bytes.saturating_add(js.heap.stats().page_bytes.saturating_mul(3));
        bytes = bytes.saturating_add((js.doc.nodes.len() as u64).saturating_mul(192));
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
    }
    for child in tab.frames.child_tabs() {
        bytes = bytes.saturating_add(estimate_live_page_bytes(child));
    }
    bytes
}

impl Tab {
    fn tab_settled_for_cache(&self, top: bool) -> bool {
        if !top && self.frames.is_visual_mirror {
            return true;
        }
        if top {
            if self.worker.is_some()
                || self.frames.context.is_some()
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
            if !matches!(
                self.url.scheme.as_str(),
                "http" | "https" | "data" | "file"
            ) {
                return false;
            }
            if self.doc_committed_gen != Some(self.nav_generation) {
                return false;
            }
        }
        let Some(js) = &self.js else {
            return !top && !self.is_loading();
        };
        if !js.bfcache_eligible() {
            return false;
        }
        if self.is_loading()
            || self.needs_style_and_layout
            || self.hover_style_dirty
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
        for child in self.frames.child_tabs() {
            if !child.tab_settled_for_cache(false) {
                return false;
            }
        }
        true
    }

    pub(super) fn bfcache_eligible(&self) -> bool {
        self.tab_settled_for_cache(true)
    }

    fn dispatch_page_event_tree(&mut self, event_type: &str, persisted: bool) {
        if let Some(js) = &mut self.js {
            js.bfcache_dispatch_page_event(event_type, persisted);
        }
        for child in self.frames.child_tabs_mut() {
            child.dispatch_page_event_tree(event_type, persisted);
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
            window_name: self.window_name.clone(),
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
            last_link_scan_gen: self.last_link_scan_gen,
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
        self.window_name = state.window_name;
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
        self.last_link_scan_gen = state.last_link_scan_gen;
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
        self.edited_field = None;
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
        if !self.bfcache_eligible() {
            return false;
        }
        self.dispatch_page_event_tree("pagehide", true);
        if !self.bfcache_eligible() {
            return false;
        }
        if self.frames.context.is_none()
            && let Some(js) = &self.js
        {
            let cur_name = ferrum_js::frames::window_name(js);
            self.window_name = (!cur_name.is_empty()).then_some(cur_name);
        }
        let bytes = estimate_live_page_bytes(self);
        if bytes > MAX_TOTAL_BYTES {
            return false;
        }
        let document = self
            .entries
            .get(self.history_idx)
            .map_or(self.nav_generation, |entry| entry.document);
        let document = if document == 0 { self.nav_generation } else { document };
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
        self.frames.reset();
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
        self.last_link_scan_gen = u64::MAX;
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
        // A restored document is served entirely from the local page cache.
        self.loaded_from_cache = true;
        self.restore_scroll = None;
        if let Some(js) = &mut self.js {
            js.bfcache_resume_clock(paused);
            js.set_gpu_video_overlay(self.gpu_video_overlay_enabled);
            if viewport_changed || dark_changed {
                js.resize_viewport(
                    (self.viewport_w / self.zoom, self.viewport_h / self.zoom),
                    self.dark_mode,
                );
            }
            if reduced_changed {
                let _ = js.set_reduced_motion(self.reduced_motion);
            }
            if language_changed {
                js.set_languages(self.language.navigator_languages());
            }
            js.update_visibility(self.page_visible, self.page_focused);
        }
        self.restore_bfcache_history(target_idx, park_idx);
        self.clamp_scroll();
        if let Some(js) = &mut self.js {
            let pos = (self.scroll_x / self.zoom, self.scroll_y / self.zoom);
            if js.scroll_pos != pos {
                js.scroll_pos = pos;
                super::view::notify(js, None);
            }
        }
        self.dispatch_page_event_tree("pageshow", true);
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

    /// Restores a parked document entry for a cross-document history step.
    /// Returns false without touching the tab when no cached page exists.
    pub(super) fn try_restore_from_bfcache(
        &mut self,
        idx: usize,
        _storage: &mut BrowserStorage,
    ) -> bool {
        let target_doc = match self.entries.get(idx) {
            Some(entry) if idx < self.history.len() => entry.document,
            _ => return false,
        };
        if target_doc == 0 || !self.bfcache.contains(target_doc) {
            return false;
        }
        if self.frames.context.is_none()
            && let Some(js) = &self.js
        {
            let cur_name = ferrum_js::frames::window_name(js);
            self.window_name = (!cur_name.is_empty()).then_some(cur_name);
        }
        let Some(cached) = self.bfcache.take(target_doc) else {
            return false;
        };
        if cached.state.js_enabled != self.js_enabled {
            // Scripting was toggled while the page was parked; fall back to a
            // fresh document so the runtime's scripting policy stays exact.
            return false;
        }
        let _ = self.park_current_page();
        self.reset_page_after_leave();
        self.history_idx = idx;
        self.restore_cached_page(cached, idx)
    }
}
