//! Browser Tab state & full asynchronous Page Pipeline:
//! Navigation -> HTTP Cache / Network Workers -> CSP / HSTS / Cookies -> HTML5 -> CSS3 -> JS/Wasm/WebGL -> Layout -> Paint.

use crate::pages::{generate_error_page, generate_internal_page, generate_view_source_page};
use crate::storage::BrowserStorage;
use ferrum_css::{
    compute_styles, parse_stylesheet, ComputedStyle, InteractionState, MediaViewport, Stylesheet,
};
use ferrum_html::{parse_html, Document, NodeId};
use ferrum_image::{decode_image, RgbaImage};
use ferrum_js::{dispatch_dom_event, ConsoleEntry, DomEventInit, JsRuntime, LogLevel};
use ferrum_layout::{
    build_layout_tree, find_scrollable_container_at, first_srcset_url, hit_test_webpage_scrolled,
    paint_webpage, HitResult, LayoutContext, LayoutTree, PaintWebpageParams, Rect, SearchMatch,
};
use ferrum_net::{
    extract_attachment_filename, CspPolicy, HttpClient, HttpRequest, HttpResponse, Url,
};
use ferrum_platform::{Clipboard, CursorIcon, Key, Modifiers, MouseButton};
use ferrum_render::{FontSystem, Painter};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

#[derive(Debug, Clone)]
pub struct NetLogEntry {
    pub method: String,
    pub url: String,
    pub status: u16,
    pub from_cache: bool,
    pub content_type: String,
    pub size_bytes: usize,
    pub duration_ms: u64,
}

enum PendingScript {
    Inline { nid: NodeId, code: String },
    External { seq: usize, nid: NodeId },
}

enum NetResourceKind {
    MainDocument { push_history: bool },
    ViewSourceDocument { original_url: String },
    Stylesheet {
        order_idx: usize,
        link_nid: Option<NodeId>,
    },
    ExternalScript {
        order_id: Option<usize>,
        script_nid: NodeId,
    },
    Image { raw_src: String },
    WebFont { family: String },
    Favicon,
}

struct NetWorkerMsg {
    generation: u64,
    kind: NetResourceKind,
    req_method: String,
    req_url: String,
    result: Result<HttpResponse, String>,
}

pub enum TabAction {
    None,
    OpenNewTab(Url),
    TitleOrUrlChanged,
}

pub struct Tab {
    pub id: u32,
    pub title: String,
    pub url: Url,
    pub resolve_base_url: Url,
    pub raw_html: String,
    pub favicon: Option<RgbaImage>,
    pub tls_info: Option<String>,
    pub csp: Option<CspPolicy>,
    pub loaded_from_cache: bool,

    pub history: Vec<Url>,
    pub history_idx: usize,

    pub http: HttpClient,
    tx: Sender<NetWorkerMsg>,
    rx: Receiver<NetWorkerMsg>,
    pub nav_generation: u64,
    pub pending_requests: usize,
    pub net_logs: Vec<NetLogEntry>,

    pub external_stylesheets: Vec<(usize, Stylesheet)>,
    pub stylesheets: Vec<(usize, Stylesheet)>,
    pub styles: HashMap<NodeId, ComputedStyle>,
    pub images: HashMap<String, RgbaImage>,
    fetched_bg_urls: HashSet<String>,
    fetched_css_urls: HashSet<String>,
    fetched_img_urls: HashSet<String>,
    fetched_script_urls: HashSet<String>,
    ordered_scripts: VecDeque<PendingScript>,
    defer_scripts: VecDeque<(usize, NodeId)>,
    scripts_ready: HashMap<usize, Result<String, ()>>,
    dom_load_events_fired: bool,
    next_dynamic_style_order: usize,
    pending_webfonts: Vec<(String, Vec<u8>)>,
    pub svg_cache: HashMap<(NodeId, u32, u32), RgbaImage>,
    pub layout: Option<LayoutTree>,
    pub js: Option<JsRuntime>,

    pub interaction: InteractionState,
    pub hovered_link: Option<String>,
    pub mouse_buttons_mask: i32,
    pub inspected_node: Option<NodeId>,

    // Webpage drag text selection
    pub selecting_text: bool,
    pub sel_anchor_page: Option<(f32, f32)>,
    pub sel_rects: Vec<Rect>,
    pub selected_text: String,

    pub scroll_x: f32,
    pub scroll_y: f32,
    pub elem_scroll_y: HashMap<NodeId, f32>,
    pub zoom: f32,
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub dark_mode: bool,
    pub js_enabled: bool,

    pub search_matches: Vec<SearchMatch>,
    pub active_match: Option<usize>,
    pending_fragment: Option<String>,

    pub needs_style_and_layout: bool,
    pub needs_repaint: bool,
}

impl Tab {
    pub fn new(
        id: u32,
        initial_url: Url,
        http: HttpClient,
        storage: &mut BrowserStorage,
        viewport_w: f32,
        viewport_h: f32,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let dark_mode = storage.settings.dark_mode;
        let js_enabled = storage.settings.js_enabled;
        let zoom = storage.settings.default_zoom;

        let mut tab = Self {
            id,
            title: String::from("Новая вкладка"),
            url: initial_url.clone(),
            resolve_base_url: initial_url.clone(),
            raw_html: String::new(),
            favicon: None,
            tls_info: None,
            csp: None,
            loaded_from_cache: false,
            history: Vec::new(),
            history_idx: 0,
            http,
            tx,
            rx,
            nav_generation: 0,
            pending_requests: 0,
            net_logs: Vec::new(),
            external_stylesheets: Vec::new(),
            stylesheets: Vec::new(),
            styles: HashMap::new(),
            images: HashMap::new(),
            fetched_bg_urls: HashSet::new(),
            fetched_css_urls: HashSet::new(),
            fetched_img_urls: HashSet::new(),
            fetched_script_urls: HashSet::new(),
            ordered_scripts: VecDeque::new(),
            defer_scripts: VecDeque::new(),
            scripts_ready: HashMap::new(),
            dom_load_events_fired: false,
            next_dynamic_style_order: 10_000,
            pending_webfonts: Vec::new(),
            svg_cache: HashMap::new(),
            layout: None,
            js: None,
            interaction: InteractionState::default(),
            hovered_link: None,
            mouse_buttons_mask: 0,
            inspected_node: None,
            selecting_text: false,
            sel_anchor_page: None,
            sel_rects: Vec::new(),
            selected_text: String::new(),
            scroll_x: 0.0,
            scroll_y: 0.0,
            elem_scroll_y: HashMap::new(),
            zoom,
            viewport_w: viewport_w.max(200.0),
            viewport_h: viewport_h.max(200.0),
            dark_mode,
            js_enabled,
            search_matches: Vec::new(),
            active_match: None,
            pending_fragment: None,
            needs_style_and_layout: true,
            needs_repaint: true,
        };

        tab.navigate(initial_url, true, storage);
        tab
    }

    pub fn doc(&self) -> Option<&Document> {
        self.js.as_ref().map(|j| &j.doc)
    }

    pub fn is_loading(&self) -> bool {
        self.pending_requests > 0
    }

    pub fn can_go_back(&self) -> bool {
        self.history_idx > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.history_idx + 1 < self.history.len()
    }

    pub fn go_back(&mut self, storage: &mut BrowserStorage) {
        if self.can_go_back() {
            self.history_idx -= 1;
            let target = self.history[self.history_idx].clone();
            self.navigate(target, false, storage);
        }
    }

    pub fn go_forward(&mut self, storage: &mut BrowserStorage) {
        if self.can_go_forward() {
            self.history_idx += 1;
            let target = self.history[self.history_idx].clone();
            self.navigate(target, false, storage);
        }
    }

    pub fn reload(&mut self, storage: &mut BrowserStorage) {
        let u = self.url.clone();
        self.navigate(u, false, storage);
    }

    pub fn reload_bypass_cache(&mut self, storage: &mut BrowserStorage) {
        let mut req = HttpRequest::get(self.url.clone());
        req.bypass_cache = true;
        self.send_request(req, false, storage);
    }

    pub fn stop_loading(&mut self) {
        self.nav_generation = self.nav_generation.wrapping_add(1);
        self.pending_requests = 0;
        self.needs_repaint = true;
    }

    pub fn cancel_pointer_drag(&mut self) {
        self.selecting_text = false;
        self.mouse_buttons_mask = 0;
        self.interaction.active = None;
    }

    pub fn clear_selection(&mut self) {
        self.selecting_text = false;
        self.sel_anchor_page = None;
        if !self.sel_rects.is_empty() || !self.selected_text.is_empty() {
            self.sel_rects.clear();
            self.selected_text.clear();
            self.needs_repaint = true;
        }
    }

    pub fn copy_selected_text(&self) -> bool {
        if !self.selected_text.is_empty() {
            Clipboard::set_text(&self.selected_text)
        } else {
            false
        }
    }

    pub fn navigate(&mut self, url: Url, push_history: bool, storage: &mut BrowserStorage) {
        self.send_request(HttpRequest::get(url), push_history, storage);
    }

    pub fn send_request(
        &mut self,
        req: HttpRequest,
        push_history: bool,
        storage: &mut BrowserStorage,
    ) {
        let url = req.url.clone();

        // Same-document `#fragment` jump
        if req.method == "GET"
            && !req.bypass_cache
            && url.scheme == self.url.scheme
            && url.host == self.url.host
            && url.port == self.url.port
            && url.path == self.url.path
            && url.query == self.url.query
            && url.opaque == self.url.opaque
            && url.fragment.is_some()
            && self.js.is_some()
        {
            self.url = url.clone();
            if let Some(frag) = &url.fragment {
                self.scroll_to_fragment(frag);
            }
            return;
        }

        // Flush any dirty per-origin `localStorage` before navigating away
        if let Some(js) = &mut self.js
            && js.local_storage_dirty
        {
            let orig = js.base_url.origin();
            storage.save_origin_local_storage(&orig, &js.local_storage);
            js.local_storage_dirty = false;
        }

        self.nav_generation = self.nav_generation.wrapping_add(1);
        self.pending_requests = 0;
        self.net_logs.clear();
        self.external_stylesheets.clear();
        self.stylesheets.clear();
        self.styles.clear();
        self.images.clear();
        self.svg_cache.clear();
        self.layout = None;
        self.hovered_link = None;
        self.inspected_node = None;
        self.tls_info = None;
        self.csp = None;
        self.loaded_from_cache = false;
        self.clear_selection();
        self.interaction = InteractionState::default();
        self.scroll_x = 0.0;
        self.scroll_y = 0.0;
        self.elem_scroll_y.clear();
        self.search_matches.clear();
        self.active_match = None;
        self.pending_fragment = None;
        self.url = url.clone();
        self.resolve_base_url = url.clone();

        if push_history {
            if self.history_idx + 1 < self.history.len() {
                self.history.truncate(self.history_idx + 1);
            }
            if self.history.last() != Some(&url) {
                self.history.push(url.clone());
                self.history_idx = self.history.len() - 1;
            }
        }

        // 1. Internal `about:*` pages
        if url.scheme == "about" {
            let (title, html) = generate_internal_page(
                &url.to_string(),
                url.opaque.as_deref().unwrap_or("home"),
                storage,
                &self.http,
                self.dark_mode,
            );
            self.net_logs.push(NetLogEntry {
                method: String::from("INTERNAL"),
                url: url.to_string(),
                status: 200,
                from_cache: false,
                content_type: String::from("text/html"),
                size_bytes: html.len(),
                duration_ms: 0,
            });
            self.install_html_document(url.clone(), html, Some(title), None, storage);
            return;
        }

        // 2. `view-source:<inner_url>`
        if url.scheme == "view-source" {
            let inner_raw = url.opaque.as_deref().unwrap_or("about:home");
            let inner_url =
                Url::from_user_input(inner_raw, &storage.settings.search_template);
            if inner_url.scheme == "about" {
                let (_, raw_html) = generate_internal_page(
                    &inner_url.to_string(),
                    inner_url.opaque.as_deref().unwrap_or("home"),
                    storage,
                    &self.http,
                    self.dark_mode,
                );
                let vs_html =
                    generate_view_source_page(&inner_url.to_string(), &raw_html, self.dark_mode);
                self.install_html_document(
                    url,
                    vs_html,
                    Some(format!("view-source:{inner_url}")),
                    None,
                    storage,
                );
            } else {
                self.title = format!("Загрузка view-source:{inner_url}...");
                self.spawn_net_task(
                    HttpRequest::get(inner_url.clone()),
                    NetResourceKind::ViewSourceDocument {
                        original_url: inner_url.to_string(),
                    },
                );
            }
            return;
        }

        // 3. `javascript:...` URL execution (blocked if CSP forbids inline scripts)
        if url.scheme == "javascript" {
            if let Some(csp) = &self.csp
                && !csp.allows_inline_script()
            {
                return;
            }
            if let Some(code) = &url.opaque
                && let Some(js) = &mut self.js
            {
                let _ = js.eval_script(code);
                self.needs_style_and_layout = true;
                self.needs_repaint = true;
            }
            return;
        }

        // 4. Async HTTP / HTTPS / File / Data fetch on worker thread
        self.title = format!("Загрузка {}...", url.host_header());
        self.spawn_net_task(req, NetResourceKind::MainDocument { push_history });
        self.needs_repaint = true;
    }

    fn spawn_net_task(&mut self, req: HttpRequest, kind: NetResourceKind) {
        self.pending_requests += 1;
        let generation = self.nav_generation;
        let tx = self.tx.clone();
        let client = self.http.clone();
        let req_method = req.method.clone();
        let req_url = req.url.to_string();

        thread::spawn(move || {
            let result = client.send(req);
            let _ = tx.send(NetWorkerMsg {
                generation,
                kind,
                req_method,
                req_url,
                result,
            });
        });
    }

    fn install_html_document(
        &mut self,
        final_url: Url,
        html: String,
        fallback_title: Option<String>,
        csp: Option<CspPolicy>,
        storage: &mut BrowserStorage,
    ) {
        self.url = final_url.clone();
        self.csp = csp.clone();
        self.raw_html = html.clone();
        self.external_stylesheets.clear();
        self.stylesheets.clear();
        self.fetched_bg_urls.clear();
        self.fetched_css_urls.clear();
        self.fetched_img_urls.clear();
        self.fetched_script_urls.clear();
        self.ordered_scripts.clear();
        self.defer_scripts.clear();
        self.scripts_ready.clear();
        self.dom_load_events_fired = false;
        self.interaction.focused = None;
        self.next_dynamic_style_order = 10_000;
        self.svg_cache.clear();

        let doc = parse_html(&html);
        let resolve_base = doc
            .base_href()
            .and_then(|bh| final_url.join(&bh).ok())
            .unwrap_or_else(|| final_url.clone());
        self.resolve_base_url = resolve_base.clone();

        let mut style_order = 0usize;
        let mut external_css: Vec<(usize, Url, Option<NodeId>)> = Vec::new();
        let mut scripts: Vec<(NodeId, Option<Url>, String, bool, bool)> = Vec::new();
        let mut image_urls: Vec<(String, Url)> = Vec::new();
        let mut favicon_url: Option<Url> = None;
        let mut autofocus_node: Option<NodeId> = None;

        for nid in doc.descendants(doc.root()) {
            if is_inside_inert_subtree(&doc, nid, self.js_enabled) {
                continue;
            }
            let Some(el) = doc.as_element(nid) else {
                continue;
            };
            match el.tag_name.as_str() {
                "style" => {
                    let css_text = doc.text_content(nid);
                    if !css_text.trim().is_empty() {
                        style_order += 1;
                        let sheet = parse_stylesheet(&css_text);
                        for imp in &sheet.imports {
                            if let Ok(u) = resolve_base.join(imp) {
                                let allowed = csp
                                    .as_ref()
                                    .map(|p| p.allows_url("style-src", &final_url, &u))
                                    .unwrap_or(true);
                                if allowed {
                                    style_order += 1;
                                    self.fetched_css_urls.insert(u.to_string());
                                    external_css.push((style_order, u, None));
                                }
                            }
                        }
                    }
                }
                "link" => {
                    let rel = el.get_attr("rel").unwrap_or("").to_ascii_lowercase();
                    if let Some(href) = el.get_attr("href") {
                        if rel.contains("stylesheet") {
                            if let Ok(u) = resolve_base.join(href) {
                                let allowed = csp
                                    .as_ref()
                                    .map(|p| p.allows_url("style-src", &final_url, &u))
                                    .unwrap_or(true);
                                if allowed {
                                    style_order += 1;
                                    self.fetched_css_urls.insert(u.to_string());
                                    external_css.push((style_order, u, Some(nid)));
                                }
                            }
                        } else if rel.contains("icon") && favicon_url.is_none() {
                            favicon_url = resolve_base.join(href).ok();
                        }
                    }
                }
                "script" => {
                    let stype = el.get_attr("type").unwrap_or("").to_ascii_lowercase();
                    let is_js = stype.is_empty()
                        || stype.contains("javascript")
                        || stype.contains("ecmascript")
                        || stype == "module";
                    if is_js {
                        let nonce = el.get_attr("nonce");
                        let is_async = el.get_attr("async").is_some();
                        let is_defer = el.get_attr("defer").is_some() || stype == "module";
                        if let Some(src) = el.get_attr("src") {
                            if let Ok(u) = resolve_base.join(src) {
                                let allowed = csp
                                    .as_ref()
                                    .map(|p| p.allows_script_url_with_nonce(&final_url, &u, nonce))
                                    .unwrap_or(true);
                                if allowed {
                                    self.fetched_script_urls.insert(u.to_string());
                                    scripts.push((nid, Some(u), String::new(), is_async, is_defer));
                                }
                            }
                        } else {
                            let code = doc.text_content(nid);
                            let allowed = csp
                                .as_ref()
                                .map(|p| p.allows_inline_script_with_nonce(nonce))
                                .unwrap_or(true);
                            if allowed && !code.trim().is_empty() {
                                scripts.push((nid, None, code, false, false));
                            }
                        }
                    }
                }
                "img" => {
                    let raw_src_opt = el
                        .get_attr("src")
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| el.get_attr("srcset").and_then(first_srcset_url));
                    if let Some(src) = raw_src_opt {
                        self.fetched_img_urls.insert(src.to_owned());
                        if let Ok(u) = resolve_base.join(src) {
                            let allowed = !u.scheme.eq_ignore_ascii_case("javascript")
                                && csp
                                    .as_ref()
                                    .map(|p| p.allows_url("img-src", &final_url, &u))
                                    .unwrap_or(true);
                            if allowed {
                                if u.scheme == "data" {
                                    if let Ok(resp) = self.http.send(HttpRequest::get(u))
                                        && let Ok(img) = decode_image(&resp.body)
                                    {
                                        self.images.insert(src.to_owned(), img);
                                    }
                                } else {
                                    image_urls.push((src.to_owned(), u));
                                }
                            }
                        }
                    }
                }
                "input" | "textarea" => {
                    if autofocus_node.is_none()
                        && el.get_attr("autofocus").is_some()
                        && el
                            .get_attr("type")
                            .map(|t| !t.eq_ignore_ascii_case("hidden"))
                            .unwrap_or(true)
                    {
                        autofocus_node = Some(nid);
                    }
                }
                "object" => {
                    if let Some(data) = el.get_attr("data").filter(|s| !s.trim().is_empty()) {
                        self.fetched_img_urls.insert(data.to_owned());
                        if let Ok(u) = resolve_base.join(data) {
                            if u.scheme == "data" {
                                if let Ok(resp) = self.http.send(HttpRequest::get(u))
                                    && resp
                                        .content_type()
                                        .unwrap_or("")
                                        .to_ascii_lowercase()
                                        .starts_with("image/")
                                    && let Ok(img) = decode_image(&resp.body)
                                {
                                    self.images.insert(data.to_owned(), img);
                                }
                            } else if matches!(u.scheme.as_str(), "http" | "https") {
                                image_urls.push((data.to_owned(), u));
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        let mut rt = JsRuntime::new(doc, final_url.clone(), self.http.clone());
        rt.viewport_size = (self.viewport_w / self.zoom, self.viewport_h / self.zoom);
        rt.dark_mode = self.dark_mode;
        rt.csp = csp;
        rt.local_storage = storage.load_origin_local_storage(&final_url.origin());

        if self.js_enabled {
            let mut has_blocking_ext = false;
            let mut next_seq = 1usize;
            for (script_nid, ext_opt, inline_code, is_async, is_defer) in scripts {
                if let Some(script_url) = ext_opt {
                    if is_async && !is_defer {
                        self.spawn_net_task(
                            HttpRequest::subresource_get(script_url, &final_url),
                            NetResourceKind::ExternalScript {
                                order_id: None,
                                script_nid,
                            },
                        );
                    } else if is_defer {
                        let seq = next_seq;
                        next_seq += 1;
                        self.defer_scripts.push_back((seq, script_nid));
                        self.spawn_net_task(
                            HttpRequest::subresource_get(script_url, &final_url),
                            NetResourceKind::ExternalScript {
                                order_id: Some(seq),
                                script_nid,
                            },
                        );
                    } else {
                        has_blocking_ext = true;
                        let seq = next_seq;
                        next_seq += 1;
                        self.ordered_scripts.push_back(PendingScript::External {
                            seq,
                            nid: script_nid,
                        });
                        self.spawn_net_task(
                            HttpRequest::subresource_get(script_url, &final_url),
                            NetResourceKind::ExternalScript {
                                order_id: Some(seq),
                                script_nid,
                            },
                        );
                    }
                } else if !has_blocking_ext {
                    rt.current_script = Some(script_nid);
                    let _ = rt.eval_script(&inline_code);
                    rt.current_script = None;
                } else {
                    self.ordered_scripts.push_back(PendingScript::Inline {
                        nid: script_nid,
                        code: inline_code,
                    });
                }
            }
            if self.ordered_scripts.is_empty() && self.defer_scripts.is_empty() {
                self.dom_load_events_fired = true;
                let doc_root = rt.doc.root();
                let _ = dispatch_dom_event(
                    &mut rt,
                    Some(doc_root),
                    DomEventInit {
                        event_type: String::from("DOMContentLoaded"),
                        bubbles: false,
                        ..Default::default()
                    },
                );
                let _ = dispatch_dom_event(
                    &mut rt,
                    None,
                    DomEventInit {
                        event_type: String::from("load"),
                        bubbles: false,
                        ..Default::default()
                    },
                );
            }
        }

        if rt.focus_changed {
            rt.focus_changed = false;
            self.interaction.focused = rt.focused_node;
        } else if let Some(af) = autofocus_node {
            self.interaction.focused = Some(af);
            rt.focused_node = Some(af);
        }

        self.title = rt
            .doc
            .title()
            .or(fallback_title)
            .unwrap_or_else(|| final_url.to_string());

        self.js = Some(rt);

        // Concurrent subresource fetches (respecting SameSite cookie policy via `subresource_get`)
        for (order_idx, css_url, link_nid) in external_css {
            self.spawn_net_task(
                HttpRequest::subresource_get(css_url, &final_url),
                NetResourceKind::Stylesheet {
                    order_idx,
                    link_nid,
                },
            );
        }
        for (raw_src, img_url) in image_urls.into_iter().take(64) {
            self.spawn_net_task(
                HttpRequest::subresource_get(img_url, &final_url),
                NetResourceKind::Image { raw_src },
            );
        }
        if matches!(final_url.scheme.as_str(), "http" | "https") {
            let fav = favicon_url.or_else(|| final_url.join("/favicon.ico").ok());
            if let Some(fu) = fav {
                self.spawn_net_task(
                    HttpRequest::subresource_get(fu, &final_url),
                    NetResourceKind::Favicon,
                );
            }
        }

        storage.record_visit(&self.title, &self.url.to_string());
        self.pending_fragment = final_url.fragment.clone();

        self.needs_style_and_layout = true;
        self.needs_repaint = true;
    }

    /// Polls network workers and ticks JS timers / 60 FPS `requestAnimationFrame` + GC + Storage sync.
    pub fn tick(&mut self, storage: &mut BrowserStorage) -> TabAction {
        let mut action = TabAction::None;

        // 1. Drain completed background network tasks
        while let Ok(msg) = self.rx.try_recv() {
            if msg.generation != self.nav_generation {
                continue;
            }
            self.pending_requests = self.pending_requests.saturating_sub(1);
            self.needs_repaint = true;

            match (msg.kind, msg.result) {
                (NetResourceKind::MainDocument { push_history }, Ok(resp)) => {
                    self.record_net_log(&msg.req_method, &resp);
                    self.tls_info = resp.tls_info.clone();
                    self.loaded_from_cache = resp.from_cache;
                    let final_url = resp.final_url.clone();
                    if push_history
                        && let Some(last) = self.history.get_mut(self.history_idx)
                    {
                        *last = final_url.clone();
                    }

                    // Check for `Content-Disposition: attachment` download!
                    if let Some(cd) = resp.header("content-disposition")
                        && let Some(fname) = extract_attachment_filename(cd, &final_url)
                    {
                        if let Some(rec) = storage.save_download(&fname, &final_url.to_string(), &resp.body) {
                            let dl_html = format!(
                                "<!DOCTYPE html><html><head><meta charset='utf-8'><title>Загрузка завершена</title></head>\
                                <body style='font-family:Segoe UI,sans-serif;padding:32px;background:#0f1117;color:#f1f5f9;'>\
                                <h2>Файл успешно сохранён</h2>\
                                <p>Имя файла: <b>{}</b> ({:.1} КБ)</p>\
                                <p>Путь в проекте: <code>{}</code></p>\
                                <p><a href='about:downloads' style='color:#60a5fa;'>Открыть менеджер загрузок</a></p></body></html>",
                                crate::pages::escape_html(&rec.filename),
                                rec.size_bytes as f32 / 1024.0,
                                crate::pages::escape_html(&rec.saved_rel_path)
                            );
                            self.install_html_document(final_url, dl_html, None, None, storage);
                            action = TabAction::TitleOrUrlChanged;
                            continue;
                        }
                    }

                    let ctype = resp.content_type().unwrap_or("").to_ascii_lowercase();
                    if ctype.starts_with("image/") {
                        if let Ok(img) = decode_image(&resp.body) {
                            let u_str = final_url.to_string();
                            self.images.insert(u_str.clone(), img);
                            let html = format!(
                                "<html><body style=\"margin:0;display:flex;justify-content:center;align-items:center;background:#0f1117;min-height:100vh;\"><img src=\"{u_str}\"></body></html>"
                            );
                            self.install_html_document(final_url, html, None, resp.csp, storage);
                        }
                    } else {
                        let html = resp.text();
                        self.install_html_document(final_url, html, None, resp.csp, storage);
                    }
                    action = TabAction::TitleOrUrlChanged;
                }
                (NetResourceKind::MainDocument { .. }, Err(err)) => {
                    self.net_logs.push(NetLogEntry {
                        method: msg.req_method,
                        url: msg.req_url.clone(),
                        status: 0,
                        from_cache: false,
                        content_type: String::from("error"),
                        size_bytes: 0,
                        duration_ms: 0,
                    });
                    let err_html = generate_error_page(&msg.req_url, &err, self.dark_mode);
                    let u = self.url.clone();
                    self.install_html_document(
                        u,
                        err_html,
                        Some(String::from("Ошибка загрузки")),
                        None,
                        storage,
                    );
                    action = TabAction::TitleOrUrlChanged;
                }
                (NetResourceKind::ViewSourceDocument { original_url }, Ok(resp)) => {
                    self.record_net_log(&msg.req_method, &resp);
                    let raw = resp.text();
                    let vs_html = generate_view_source_page(&original_url, &raw, self.dark_mode);
                    let u = self.url.clone();
                    self.install_html_document(
                        u,
                        vs_html,
                        Some(format!("view-source:{original_url}")),
                        None,
                        storage,
                    );
                    action = TabAction::TitleOrUrlChanged;
                }
                (NetResourceKind::ViewSourceDocument { original_url }, Err(err)) => {
                    let err_html = generate_error_page(&original_url, &err, self.dark_mode);
                    let u = self.url.clone();
                    self.install_html_document(u, err_html, None, None, storage);
                }
                (NetResourceKind::Stylesheet { order_idx, link_nid }, css_res) => {
                    let mut loaded_ok = false;
                    if let Ok(resp) = css_res {
                        self.record_net_log(&msg.req_method, &resp);
                        if resp.status < 400 {
                            // Standards Mode / MIME security: ignore stylesheets served as non-CSS (e.g. `text/html` like Acid3 `empty.css`)
                            let ct = resp.content_type().unwrap_or("").to_ascii_lowercase();
                            let blocked_mime = !ct.is_empty()
                                && !ct.contains("css")
                                && (ct.contains("html")
                                    || ct.contains("javascript")
                                    || ct.contains("json")
                                    || ct.contains("text/plain")
                                    || ct.contains("xml")
                                    || ct.contains("image/")
                                    || resp.nosniff);
                            if !blocked_mime {
                                let css_text = resp.text();
                                let sheet = parse_stylesheet(&css_text);
                                self.external_stylesheets.push((order_idx, sheet));
                                self.external_stylesheets.sort_by_key(|(ord, _)| *ord);
                                self.needs_style_and_layout = true;
                                loaded_ok = true;
                            }
                        }
                    }
                    if self.js_enabled
                        && let Some(lnid) = link_nid
                        && let Some(js) = &mut self.js
                    {
                        let _ = dispatch_dom_event(
                            js,
                            Some(lnid),
                            DomEventInit {
                                event_type: String::from(if loaded_ok { "load" } else { "error" }),
                                bubbles: false,
                                ..Default::default()
                            },
                        );
                        if js.dom_mutated {
                            js.dom_mutated = false;
                            self.needs_style_and_layout = true;
                            self.needs_repaint = true;
                        }
                    }
                }
                (NetResourceKind::ExternalScript { order_id, script_nid }, script_res) => {
                    let code_res = match script_res {
                        Ok(resp) => {
                            self.record_net_log(&msg.req_method, &resp);
                            if resp.status < 400 {
                                Ok(resp.text())
                            } else {
                                Err(())
                            }
                        }
                        Err(_) => Err(()),
                    };
                    if self.js_enabled {
                        if let Some(seq) = order_id {
                            self.scripts_ready.insert(seq, code_res);
                            self.flush_ordered_scripts();
                        } else if let Some(js) = &mut self.js {
                            match code_res {
                                Ok(code) => {
                                    js.current_script = Some(script_nid);
                                    let _ = js.eval_script(&code);
                                    js.current_script = None;
                                    let _ = dispatch_dom_event(
                                        js,
                                        Some(script_nid),
                                        DomEventInit {
                                            event_type: String::from("load"),
                                            bubbles: false,
                                            ..Default::default()
                                        },
                                    );
                                }
                                Err(()) => {
                                    let _ = dispatch_dom_event(
                                        js,
                                        Some(script_nid),
                                        DomEventInit {
                                            event_type: String::from("error"),
                                            bubbles: false,
                                            ..Default::default()
                                        },
                                    );
                                }
                            }
                            if js.focus_changed {
                                js.focus_changed = false;
                                self.interaction.focused = js.focused_node;
                                self.needs_style_and_layout = true;
                                self.needs_repaint = true;
                            }
                            if js.dom_mutated {
                                js.dom_mutated = false;
                                self.needs_style_and_layout = true;
                                self.needs_repaint = true;
                            }
                        }
                    }
                }
                (NetResourceKind::Image { raw_src }, img_res) => {
                    let mut decoded_ok = false;
                    if let Ok(resp) = img_res {
                        self.record_net_log(&msg.req_method, &resp);
                        if resp.status < 400
                            && let Ok(img) = decode_image(&resp.body)
                        {
                            if let Some(js) = &mut self.js {
                                js.images.insert(raw_src.clone(), img.clone());
                            }
                            self.images.insert(raw_src.clone(), img);
                            self.needs_style_and_layout = true;
                            self.needs_repaint = true;
                            decoded_ok = true;
                        }
                    }
                    if self.js_enabled
                        && let Some(js) = &mut self.js
                    {
                        let targets: Vec<NodeId> = js
                            .doc
                            .descendants(js.doc.root())
                            .into_iter()
                            .filter(|&nid| {
                                js.doc.as_element(nid).is_some_and(|el| {
                                    el.tag_name == "img"
                                        && (el.get_attr("src") == Some(raw_src.as_str())
                                            || el
                                                .get_attr("srcset")
                                                .and_then(first_srcset_url)
                                                == Some(raw_src.as_str()))
                                })
                            })
                            .collect();
                        let ev_name = if decoded_ok { "load" } else { "error" };
                        for tid in targets {
                            let _ = dispatch_dom_event(
                                js,
                                Some(tid),
                                DomEventInit {
                                    event_type: String::from(ev_name),
                                    bubbles: false,
                                    ..Default::default()
                                },
                            );
                        }
                        if js.dom_mutated {
                            js.dom_mutated = false;
                            self.needs_style_and_layout = true;
                            self.needs_repaint = true;
                        }
                    }
                }
                (NetResourceKind::WebFont { family }, Ok(resp)) => {
                    self.record_net_log(&msg.req_method, &resp);
                    if resp.status < 400 && !resp.body.is_empty() {
                        self.pending_webfonts.push((family, resp.body));
                        self.needs_style_and_layout = true;
                        self.needs_repaint = true;
                    }
                }
                (NetResourceKind::Favicon, Ok(resp)) => {
                    if resp.status < 400
                        && let Ok(img) = decode_image(&resp.body)
                    {
                        self.favicon = Some(img);
                        self.needs_repaint = true;
                    }
                }
                _ => {}
            }
        }

        // 2. Tick JS timers, 60 FPS `requestAnimationFrame`, GC & `localStorage` persistence
        let mut js_nav: Option<String> = None;
        let mut js_reload = false;
        let mut js_scroll: Option<(f32, f32)> = None;
        if let Some(js) = &mut self.js {
            js.viewport_size = (self.viewport_w / self.zoom, self.viewport_h / self.zoom);
            js.scroll_pos = (self.scroll_x / self.zoom, self.scroll_y / self.zoom);
            js.dark_mode = self.dark_mode;

            if js.tick_timers_and_raf() {
                self.needs_repaint = true;
            }
            for (&fnid, full_url) in &js.loaded_frame_urls {
                self.interaction.visited_hrefs.insert(full_url.clone());
                if let Some(raw_src) = js.doc.get_attribute(fnid, "src") {
                    self.interaction.visited_hrefs.insert(raw_src);
                }
            }
            if js.local_storage_dirty {
                let orig = js.base_url.origin();
                storage.save_origin_local_storage(&orig, &js.local_storage);
                js.local_storage_dirty = false;
            }
            if js.focus_changed {
                js.focus_changed = false;
                if self.interaction.focused != js.focused_node {
                    self.interaction.focused = js.focused_node;
                    self.needs_style_and_layout = true;
                    self.needs_repaint = true;
                }
            }
            if js.dom_mutated {
                js.dom_mutated = false;
                self.needs_style_and_layout = true;
                self.needs_repaint = true;
                if let Some(new_t) = js.doc.title()
                    && new_t != self.title
                {
                    self.title = new_t;
                    action = TabAction::TitleOrUrlChanged;
                }
            }
            js_scroll = js.pending_scroll.take();
            js_nav = js.pending_navigation.take();
            if js.pending_reload {
                js.pending_reload = false;
                js_reload = true;
            }
        }
        if let Some((sx, sy)) = js_scroll {
            self.scroll_x = sx * self.zoom;
            self.scroll_y = sy * self.zoom;
            self.clamp_scroll();
            self.needs_repaint = true;
        }

        if let Some(nav_str) = js_nav {
            if let Ok(target) = self.resolve_base_url.join(&nav_str) {
                self.navigate(target, true, storage);
                action = TabAction::TitleOrUrlChanged;
            }
        } else if js_reload {
            self.reload(storage);
        }

        action
    }

    fn record_net_log(&mut self, method: &str, resp: &HttpResponse) {
        self.net_logs.push(NetLogEntry {
            method: method.to_owned(),
            url: resp.final_url.to_string(),
            status: resp.status,
            from_cache: resp.from_cache,
            content_type: resp
                .content_type()
                .unwrap_or("unknown")
                .split(';')
                .next()
                .unwrap_or("unknown")
                .to_owned(),
            size_bytes: resp.body.len(),
            duration_ms: resp.duration_ms,
        });
    }

    pub fn set_viewport(&mut self, w: f32, h: f32, dark_mode: bool) {
        let nw = w.max(120.0);
        let nh = h.max(120.0);
        if (self.viewport_w - nw).abs() > 0.5
            || (self.viewport_h - nh).abs() > 0.5
            || self.dark_mode != dark_mode
        {
            self.viewport_w = nw;
            self.viewport_h = nh;
            let theme_changed = self.dark_mode != dark_mode;
            self.dark_mode = dark_mode;
            self.needs_style_and_layout = true;
            self.needs_repaint = true;

            if !theme_changed
                && let Some(js) = &mut self.js
            {
                js.viewport_size = (nw / self.zoom, nh / self.zoom);
                let _ = dispatch_dom_event(
                    js,
                    None,
                    DomEventInit {
                        event_type: String::from("resize"),
                        bubbles: false,
                        ..Default::default()
                    },
                );
            }
        }
    }

    pub fn set_zoom(&mut self, new_zoom: f32) {
        let z = (new_zoom * 20.0).round() / 20.0;
        let z = z.clamp(0.5, 3.0);
        if (self.zoom - z).abs() > 0.01 {
            self.zoom = z;
            self.needs_style_and_layout = true;
            self.needs_repaint = true;
        }
    }

    pub fn ensure_layout(&mut self, fonts: &mut FontSystem) {
        if !self.pending_webfonts.is_empty() {
            for (fam, bytes) in std::mem::take(&mut self.pending_webfonts) {
                fonts.register_web_font(&fam, bytes);
            }
            self.needs_style_and_layout = true;
        }
        if !self.needs_style_and_layout && self.layout.is_some() {
            return;
        }
        let Some(js) = &mut self.js else {
            return;
        };

        // Re-collect live `<style>` and `<link rel="stylesheet">` tags in exact DOM document order!
        let ext_map: HashMap<usize, &Stylesheet> = self
            .external_stylesheets
            .iter()
            .map(|(ord, s)| (*ord, s))
            .collect();
        let mut combined_sheets: Vec<Stylesheet> = Vec::new();
        let mut dom_order = 0usize;
        let mut used_ext_orders: HashSet<usize> = HashSet::new();
        for nid in js.doc.descendants(js.doc.root()) {
            if is_inside_inert_subtree(&js.doc, nid, self.js_enabled) {
                continue;
            }
            let Some(el) = js.doc.as_element(nid) else {
                continue;
            };
            if el.tag_name == "style" {
                let txt = js.doc.text_content(nid);
                if !txt.trim().is_empty() {
                    dom_order += 1;
                    let sheet = parse_stylesheet(&txt);
                    let import_cnt = sheet.imports.len();
                    combined_sheets.push(sheet);
                    for _ in 0..import_cnt {
                        dom_order += 1;
                        if let Some(s) = ext_map.get(&dom_order) {
                            combined_sheets.push((*s).clone());
                            used_ext_orders.insert(dom_order);
                        }
                    }
                }
            } else if el.tag_name == "link"
                && el
                    .get_attr("rel")
                    .is_some_and(|r| r.to_ascii_lowercase().contains("stylesheet"))
                && el.get_attr("href").is_some()
            {
                dom_order += 1;
                if let Some(s) = ext_map.get(&dom_order) {
                    combined_sheets.push((*s).clone());
                    used_ext_orders.insert(dom_order);
                }
            }
        }
        for (ord, s) in &self.external_stylesheets {
            if !used_ext_orders.contains(ord) {
                combined_sheets.push(s.clone());
            }
        }
        self.stylesheets = combined_sheets
            .iter()
            .enumerate()
            .map(|(i, s)| (i, s.clone()))
            .collect();

        let css_vp = MediaViewport {
            width: (self.viewport_w / self.zoom).max(120.0),
            height: (self.viewport_h / self.zoom).max(120.0),
            dark_mode: self.dark_mode,
        };

        self.styles = compute_styles(&js.doc, &combined_sheets, css_vp, &self.interaction);

        // Fetch CSS `@font-face` TrueType webfonts
        let mut pending_font_fetches: Vec<(String, Url)> = Vec::new();
        for sheet in &combined_sheets {
            for (fam, raw_url) in &sheet.font_faces {
                let key = format!("font:{fam}:{raw_url}");
                if self.fetched_bg_urls.insert(key)
                    && let Ok(u) = self.resolve_base_url.join(raw_url)
                    && matches!(u.scheme.as_str(), "http" | "https")
                {
                    pending_font_fetches.push((fam.clone(), u));
                }
            }
        }

        // Fetch CSS `background-image: url(...)` and `mask-image: url(...)` assets
        // (including `::before` / `::after` icon masks, HN `triangle.svg`, and `data:` URIs)
        let mut pending_bg_fetches: Vec<(String, Url)> = Vec::new();
        let mut css_img_urls: Vec<String> = Vec::new();
        for st in self.styles.values() {
            if let Some(ref u) = st.background_image_url {
                css_img_urls.push(u.clone());
            }
            if let Some(ref u) = st.mask_image_url {
                css_img_urls.push(u.clone());
            }
            if let Some(ref b) = st.before_block {
                if let Some(ref u) = b.background_image_url {
                    css_img_urls.push(u.clone());
                }
                if let Some(ref u) = b.mask_image_url {
                    css_img_urls.push(u.clone());
                }
            }
            if let Some(ref a) = st.after_block {
                if let Some(ref u) = a.background_image_url {
                    css_img_urls.push(u.clone());
                }
                if let Some(ref u) = a.mask_image_url {
                    css_img_urls.push(u.clone());
                }
            }
        }
        for bg_raw in css_img_urls {
            if self.fetched_bg_urls.len() >= 96 {
                break;
            }
            if !self.images.contains_key(&bg_raw) && self.fetched_bg_urls.insert(bg_raw.clone()) {
                let parsed = if bg_raw.starts_with("data:") {
                    Url::parse(&bg_raw).ok()
                } else {
                    self.resolve_base_url.join(&bg_raw).ok()
                };
                if let Some(u) = parsed {
                    let allowed = !u.scheme.eq_ignore_ascii_case("javascript")
                        && self
                            .csp
                            .as_ref()
                            .map(|p| p.allows_url("img-src", &self.url, &u))
                            .unwrap_or(true);
                    if allowed {
                        if u.scheme == "data" {
                            if let Ok(resp) = self.http.send(HttpRequest::get(u))
                                && let Ok(img) = decode_image(&resp.body)
                            {
                                self.images.insert(bg_raw, img);
                            }
                        } else {
                            pending_bg_fetches.push((bg_raw, u));
                        }
                    }
                }
            }
        }

        // Scan DOM for dynamically inserted `<link rel="stylesheet">`, `<img>`, `<object>`, and `<script src>` elements
        let mut pending_css_fetches: Vec<(usize, Url, NodeId)> = Vec::new();
        let mut pending_img_fetches: Vec<(String, Url)> = Vec::new();
        let mut pending_script_fetches: Vec<(NodeId, Url)> = Vec::new();
        for nid in js.doc.descendants(js.doc.root()) {
            if is_inside_inert_subtree(&js.doc, nid, self.js_enabled) {
                continue;
            }
            let Some(el) = js.doc.as_element(nid) else {
                continue;
            };
            match el.tag_name.as_str() {
                "link" => {
                    if el
                        .get_attr("rel")
                        .is_some_and(|r| r.to_ascii_lowercase().contains("stylesheet"))
                        && let Some(href) = el.get_attr("href")
                        && let Ok(u) = self.resolve_base_url.join(href)
                    {
                        let key = u.to_string();
                        if self.fetched_css_urls.len() < 160 && self.fetched_css_urls.insert(key) {
                            let allowed = self
                                .csp
                                .as_ref()
                                .map(|p| p.allows_url("style-src", &self.url, &u))
                                .unwrap_or(true);
                            if allowed {
                                self.next_dynamic_style_order += 1;
                                pending_css_fetches.push((self.next_dynamic_style_order, u, nid));
                            }
                        }
                    }
                }
                "img" => {
                    let raw_src_opt = el
                        .get_attr("src")
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| el.get_attr("srcset").and_then(first_srcset_url));
                    if let Some(raw_src) = raw_src_opt
                        && !self.images.contains_key(raw_src)
                        && self.fetched_img_urls.len() < 160
                        && self.fetched_img_urls.insert(raw_src.to_owned())
                    {
                        let parsed = if raw_src.starts_with("data:") {
                            Url::parse(raw_src).ok()
                        } else {
                            self.resolve_base_url.join(raw_src).ok()
                        };
                        if let Some(u) = parsed {
                            let allowed = !u.scheme.eq_ignore_ascii_case("javascript")
                                && self
                                    .csp
                                    .as_ref()
                                    .map(|p| p.allows_url("img-src", &self.url, &u))
                                    .unwrap_or(true);
                            if allowed {
                                if u.scheme == "data" {
                                    if let Ok(resp) = self.http.send(HttpRequest::get(u))
                                        && let Ok(img) = decode_image(&resp.body)
                                    {
                                        js.images.insert(raw_src.to_owned(), img.clone());
                                        self.images.insert(raw_src.to_owned(), img);
                                    }
                                } else {
                                    pending_img_fetches.push((raw_src.to_owned(), u));
                                }
                            }
                        }
                    }
                }
                "object" => {
                    if let Some(data) = el.get_attr("data").filter(|s| !s.trim().is_empty())
                        && !self.images.contains_key(data)
                        && self.fetched_img_urls.len() < 160
                        && self.fetched_img_urls.insert(data.to_owned())
                        && let Ok(u) = self.resolve_base_url.join(data)
                    {
                        if u.scheme == "data" {
                            if let Ok(resp) = self.http.send(HttpRequest::get(u))
                                && resp
                                    .content_type()
                                    .unwrap_or("")
                                    .to_ascii_lowercase()
                                    .starts_with("image/")
                                && let Ok(img) = decode_image(&resp.body)
                            {
                                js.images.insert(data.to_owned(), img.clone());
                                self.images.insert(data.to_owned(), img);
                            }
                        } else if matches!(u.scheme.as_str(), "http" | "https") {
                            pending_img_fetches.push((data.to_owned(), u));
                        }
                    }
                }
                "script" if self.js_enabled => {
                    let stype = el.get_attr("type").unwrap_or("").to_ascii_lowercase();
                    let is_js = stype.is_empty()
                        || stype.contains("javascript")
                        || stype.contains("ecmascript")
                        || stype == "module";
                    if is_js
                        && let Some(src) = el.get_attr("src").filter(|s| !s.trim().is_empty())
                        && let Ok(u) = self.resolve_base_url.join(src)
                    {
                        let key = u.to_string();
                        if self.fetched_script_urls.len() < 64
                            && self.fetched_script_urls.insert(key)
                        {
                            let nonce = el.get_attr("nonce");
                            let allowed = self
                                .csp
                                .as_ref()
                                .map(|p| p.allows_script_url_with_nonce(&self.url, &u, nonce))
                                .unwrap_or(true);
                            if allowed {
                                pending_script_fetches.push((nid, u));
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        let tree = build_layout_tree(LayoutContext {
            doc: &js.doc,
            styles: &self.styles,
            fonts,
            images: &self.images,
            viewport_w: css_vp.width,
            viewport_h: css_vp.height,
        });

        js.node_bounds.clear();
        for (&nid, &r) in &tree.node_bounds {
            js.node_bounds.insert(nid, (r.x, r.y, r.width, r.height));
        }

        self.layout = Some(tree);
        self.needs_style_and_layout = false;
        self.clamp_scroll();
        if let Some(frag) = self.pending_fragment.take() {
            self.scroll_to_fragment(&frag);
        }
        let referrer = self.url.clone();
        for (order_idx, css_url, link_nid) in pending_css_fetches {
            self.spawn_net_task(
                HttpRequest::subresource_get(css_url, &referrer),
                NetResourceKind::Stylesheet {
                    order_idx,
                    link_nid: Some(link_nid),
                },
            );
        }
        for (family, font_url) in pending_font_fetches {
            self.spawn_net_task(
                HttpRequest::subresource_get(font_url, &referrer),
                NetResourceKind::WebFont { family },
            );
        }
        for (raw_src, img_url) in pending_bg_fetches {
            self.spawn_net_task(
                HttpRequest::subresource_get(img_url, &referrer),
                NetResourceKind::Image { raw_src },
            );
        }
        for (raw_src, img_url) in pending_img_fetches {
            self.spawn_net_task(
                HttpRequest::subresource_get(img_url, &referrer),
                NetResourceKind::Image { raw_src },
            );
        }
        for (script_nid, script_url) in pending_script_fetches {
            self.spawn_net_task(
                HttpRequest::subresource_get(script_url, &referrer),
                NetResourceKind::ExternalScript {
                    order_id: None,
                    script_nid,
                },
            );
        }
    }

    /// Executes ready parser-inserted blocking & deferred `<script>` elements in strict HTML5 document order,
    /// firing `script.onload` / `script.onerror` on each and `DOMContentLoaded` + `window.load` once drained.
    fn flush_ordered_scripts(&mut self) {
        let Some(js) = &mut self.js else {
            return;
        };
        let mut ran_any = false;
        while let Some(front) = self.ordered_scripts.front() {
            let ready = match front {
                PendingScript::Inline { .. } => true,
                PendingScript::External { seq, .. } => self.scripts_ready.contains_key(seq),
            };
            if !ready {
                break;
            }
            match self.ordered_scripts.pop_front().unwrap() {
                PendingScript::Inline { nid, code } => {
                    js.current_script = Some(nid);
                    let _ = js.eval_script(&code);
                    js.current_script = None;
                    ran_any = true;
                }
                PendingScript::External { seq, nid } => {
                    match self.scripts_ready.remove(&seq) {
                        Some(Ok(code)) => {
                            js.current_script = Some(nid);
                            let _ = js.eval_script(&code);
                            js.current_script = None;
                            let _ = dispatch_dom_event(
                                js,
                                Some(nid),
                                DomEventInit {
                                    event_type: String::from("load"),
                                    bubbles: false,
                                    ..Default::default()
                                },
                            );
                        }
                        _ => {
                            let _ = dispatch_dom_event(
                                js,
                                Some(nid),
                                DomEventInit {
                                    event_type: String::from("error"),
                                    bubbles: false,
                                    ..Default::default()
                                },
                            );
                        }
                    }
                    ran_any = true;
                }
            }
        }

        if self.ordered_scripts.is_empty() {
            while let Some(&(seq, _)) = self.defer_scripts.front() {
                if !self.scripts_ready.contains_key(&seq) {
                    break;
                }
                let (seq, nid) = self.defer_scripts.pop_front().unwrap();
                match self.scripts_ready.remove(&seq) {
                    Some(Ok(code)) => {
                        js.current_script = Some(nid);
                        let _ = js.eval_script(&code);
                        js.current_script = None;
                        let _ = dispatch_dom_event(
                            js,
                            Some(nid),
                            DomEventInit {
                                event_type: String::from("load"),
                                bubbles: false,
                                ..Default::default()
                            },
                        );
                    }
                    _ => {
                        let _ = dispatch_dom_event(
                            js,
                            Some(nid),
                            DomEventInit {
                                event_type: String::from("error"),
                                bubbles: false,
                                ..Default::default()
                            },
                        );
                    }
                }
                ran_any = true;
            }
        }

        if self.ordered_scripts.is_empty()
            && self.defer_scripts.is_empty()
            && !self.dom_load_events_fired
        {
            self.dom_load_events_fired = true;
            let doc_root = js.doc.root();
            let _ = dispatch_dom_event(
                js,
                Some(doc_root),
                DomEventInit {
                    event_type: String::from("DOMContentLoaded"),
                    bubbles: false,
                    ..Default::default()
                },
            );
            let _ = dispatch_dom_event(
                js,
                None,
                DomEventInit {
                    event_type: String::from("load"),
                    bubbles: false,
                    ..Default::default()
                },
            );
            ran_any = true;
        }

        if ran_any {
            if js.focus_changed {
                js.focus_changed = false;
                self.interaction.focused = js.focused_node;
            }
            if js.dom_mutated {
                js.dom_mutated = false;
            }
            self.needs_style_and_layout = true;
            self.needs_repaint = true;
        }
    }

    pub fn max_scroll_y(&self) -> f32 {
        if let Some(lt) = &self.layout {
            (lt.content_height * self.zoom - self.viewport_h).max(0.0)
        } else {
            0.0
        }
    }

    pub fn clamp_scroll(&mut self) {
        let max_y = self.max_scroll_y();
        self.scroll_y = self.scroll_y.clamp(0.0, max_y);
        self.scroll_x = self.scroll_x.max(0.0);
    }

    /// Returns `true` when `<body>` or `<html>` explicitly locks scrolling via `overflow: hidden`
    /// (e.g. while a modal dialog is open with `.EM1Mrb { overflow: hidden }`).
    fn root_scroll_locked(&self) -> bool {
        let Some(js) = &self.js else {
            return false;
        };
        for nid_opt in [js.doc.body(), js.doc.document_element()] {
            if let Some(nid) = nid_opt
                && let Some(st) = self.styles.get(&nid)
                && st.overflow_hidden
                && !st.overflow_y_scrollable
            {
                return true;
            }
        }
        false
    }

    /// Scrolls the deepest scrollable (`overflow-y: auto | scroll`) container under
    /// `(screen_x, screen_y)` if it can absorb `dy`; otherwise falls back to document scrolling.
    pub fn scroll_at(
        &mut self,
        vp_rect: Rect,
        screen_x: f32,
        screen_y: f32,
        dx: f32,
        dy: f32,
    ) {
        if dy.abs() > 0.1
            && let Some(layout) = &self.layout
            && let Some((cid, max_s)) = find_scrollable_container_at(
                layout,
                vp_rect,
                screen_x,
                screen_y,
                self.scroll_x,
                self.scroll_y,
                self.zoom,
                Some(&self.elem_scroll_y),
            )
        {
            let cur = self.elem_scroll_y.get(&cid).copied().unwrap_or(0.0);
            let next = (cur + dy / self.zoom.max(0.1)).clamp(0.0, max_s);
            if (next - cur).abs() > 0.1 {
                self.elem_scroll_y.insert(cid, next);
                self.needs_repaint = true;
                return;
            }
            if self
                .styles
                .get(&cid)
                .is_some_and(|s| s.position == ferrum_css::Position::Fixed)
            {
                return;
            }
        }
        self.scroll_by(dx, dy);
    }

    pub fn scroll_by(&mut self, dx: f32, dy: f32) {
        if self.root_scroll_locked() {
            return;
        }
        let old_y = self.scroll_y;
        self.scroll_x = (self.scroll_x + dx).max(0.0);
        self.scroll_y += dy;
        self.clamp_scroll();
        if (self.scroll_y - old_y).abs() > 0.1 {
            self.needs_repaint = true;
            if let Some(js) = &mut self.js {
                js.scroll_pos = (self.scroll_x / self.zoom, self.scroll_y / self.zoom);
                let _ = dispatch_dom_event(
                    js,
                    None,
                    DomEventInit {
                        event_type: String::from("scroll"),
                        bubbles: false,
                        ..Default::default()
                    },
                );
            }
        }
    }

    fn scroll_to_fragment(&mut self, frag: &str) {
        if frag.is_empty() {
            return;
        }
        let target_node = self.js.as_ref().and_then(|js| {
            js.doc.get_element_by_id(frag).or_else(|| {
                js.doc.descendants(js.doc.root()).into_iter().find(|&id| {
                    js.doc.as_element(id).and_then(|e| e.get_attr("name")) == Some(frag)
                })
            })
        });
        if let (Some(nid), Some(lt)) = (target_node, &self.layout)
            && let Some(r) = lt.node_bounds.get(&nid)
        {
            self.scroll_y = (r.y * self.zoom).max(0.0);
            self.clamp_scroll();
            self.needs_repaint = true;
        }
    }

    pub fn update_find_query(&mut self, query: &str) {
        if let Some(lt) = &self.layout {
            self.search_matches = lt.find_text_matches(query);
            self.active_match = if self.search_matches.is_empty() {
                None
            } else {
                Some(0)
            };
            self.scroll_to_active_match();
            self.needs_repaint = true;
        }
    }

    pub fn step_find_match(&mut self, forward: bool) {
        let n = self.search_matches.len();
        if n == 0 {
            return;
        }
        let cur = self.active_match.unwrap_or(0);
        self.active_match = Some(if forward {
            (cur + 1) % n
        } else {
            (cur + n - 1) % n
        });
        self.scroll_to_active_match();
        self.needs_repaint = true;
    }

    fn scroll_to_active_match(&mut self) {
        if let Some(idx) = self.active_match
            && let Some(m) = self.search_matches.get(idx)
            && !m.is_fixed
        {
            let target_y = m.rect.y * self.zoom - self.viewport_h * 0.35;
            self.scroll_y = target_y.max(0.0);
            self.clamp_scroll();
        }
    }

    pub fn paint(
        &mut self,
        painter: &mut Painter,
        fonts: &mut FontSystem,
        vp_rect: Rect,
        caret_visible: bool,
    ) {
        self.set_viewport(vp_rect.width, vp_rect.height, self.dark_mode);
        self.ensure_layout(fonts);

        if let (Some(js), Some(layout)) = (&self.js, &self.layout) {
            paint_webpage(
                painter,
                fonts,
                PaintWebpageParams {
                    doc: &js.doc,
                    layout,
                    styles: &self.styles,
                    images: &self.images,
                    svg_cache: &mut self.svg_cache,
                    viewport_rect: vp_rect,
                    scroll_x: self.scroll_x,
                    scroll_y: self.scroll_y,
                    zoom: self.zoom,
                    focused_node: self.interaction.focused,
                    caret_visible,
                    search_matches: &self.search_matches,
                    active_match_idx: self.active_match,
                    selection_rects: &self.sel_rects,
                    inspected_node: self.inspected_node,
                    elem_scroll_y: Some(&self.elem_scroll_y),
                },
            );
        } else {
            let bg = if self.dark_mode {
                [15, 17, 23, 255]
            } else {
                [255, 255, 255, 255]
            };
            painter.fill_rect(vp_rect.x, vp_rect.y, vp_rect.width, vp_rect.height, bg);
        }
    }

    // --- Webpage Mouse & Keyboard Interaction ---

    pub fn hit_test(&self, vp_rect: Rect, screen_x: f32, screen_y: f32) -> Option<HitResult> {
        let (Some(js), Some(layout)) = (&self.js, &self.layout) else {
            return None;
        };
        hit_test_webpage_scrolled(
            &js.doc,
            layout,
            vp_rect,
            screen_x,
            screen_y,
            self.scroll_x,
            self.scroll_y,
            self.zoom,
            Some(&self.elem_scroll_y),
        )
    }

    pub fn handle_mouse_move(
        &mut self,
        vp_rect: Rect,
        sx: f32,
        sy: f32,
        mods: Modifiers,
    ) -> CursorIcon {
        // Handle webpage drag text selection
        if self.selecting_text
            && let (Some(anchor), Some(lt)) = (self.sel_anchor_page, &self.layout)
        {
            let cur_page = (
                (sx - vp_rect.x + self.scroll_x) / self.zoom.max(0.1),
                (sy - vp_rect.y + self.scroll_y) / self.zoom.max(0.1),
            );
            let dist = ((cur_page.0 - anchor.0).powi(2) + (cur_page.1 - anchor.1).powi(2)).sqrt();
            if dist > 6.0 {
                let (txt, rects) = lt.extract_selected_text(anchor, cur_page);
                self.selected_text = txt;
                self.sel_rects = rects;
                self.needs_repaint = true;
            }
        }

        let hit = self.hit_test(vp_rect, sx, sy);

        let mut new_hovered = std::collections::HashSet::new();
        if let (Some(h), Some(js)) = (&hit, &self.js) {
            new_hovered.insert(h.node);
            for anc in js.doc.ancestors(h.node) {
                new_hovered.insert(anc);
            }
        }
        if new_hovered != self.interaction.hovered {
            self.interaction.hovered = new_hovered;
            if self.stylesheets_use_hover() {
                self.needs_style_and_layout = true;
            }
            self.needs_repaint = true;
        }

        let next_link = hit.as_ref().and_then(|h| h.link_href.as_ref()).map(|href| {
            self.resolve_base_url
                .join(href)
                .map(|u| u.to_string())
                .unwrap_or_else(|_| href.clone())
        });
        if next_link != self.hovered_link {
            self.hovered_link = next_link;
            self.needs_repaint = true;
        }

        if let Some(js) = &mut self.js {
            let client_x = (sx - vp_rect.x) / self.zoom;
            let client_y = (sy - vp_rect.y) / self.zoom;
            let (target, ox, oy) = match &hit {
                Some(h) => (Some(h.node), h.offset_x, h.offset_y),
                None => (None, client_x, client_y),
            };
            let _ = dispatch_dom_event(
                js,
                target,
                DomEventInit {
                    event_type: String::from("mousemove"),
                    client_x,
                    client_y,
                    offset_x: ox,
                    offset_y: oy,
                    buttons: self.mouse_buttons_mask,
                    ctrl_key: mods.ctrl,
                    shift_key: mods.shift,
                    alt_key: mods.alt,
                    bubbles: true,
                    ..Default::default()
                },
            );
            if js.dom_mutated {
                js.dom_mutated = false;
                self.needs_style_and_layout = true;
                self.needs_repaint = true;
            }
        }

        if self.selecting_text {
            return CursorIcon::Text;
        }

        if let Some(h) = hit {
            if h.cursor_pointer {
                return CursorIcon::Pointer;
            }
            if let (Some(fid), Some(js)) = (h.form_input, &self.js)
                && let Some(el) = js.doc.as_element(fid)
            {
                let it = el.get_attr("type").unwrap_or("text");
                if el.tag_name == "textarea"
                    || (el.tag_name == "input"
                        && !matches!(it, "submit" | "button" | "reset" | "checkbox" | "radio"))
                {
                    return CursorIcon::Text;
                }
            }
        }
        CursorIcon::Default
    }

    pub fn handle_mouse_down(
        &mut self,
        vp_rect: Rect,
        button: MouseButton,
        sx: f32,
        sy: f32,
        mods: Modifiers,
    ) {
        let bit = match button {
            MouseButton::Left => 1,
            MouseButton::Right => 2,
            MouseButton::Middle => 4,
        };
        self.mouse_buttons_mask |= bit;

        let hit = self.hit_test(vp_rect, sx, sy);
        if button == MouseButton::Left {
            self.clear_selection();
            let is_canvas = hit
                .as_ref()
                .and_then(|h| self.js.as_ref()?.doc.as_element(h.node))
                .is_some_and(|e| e.tag_name == "canvas");
            let is_interactive = hit
                .as_ref()
                .is_some_and(|h| h.form_input.is_some() || h.link_href.is_some() || is_canvas);
            if !is_interactive {
                let page_pt = (
                    (sx - vp_rect.x + self.scroll_x) / self.zoom.max(0.1),
                    (sy - vp_rect.y + self.scroll_y) / self.zoom.max(0.1),
                );
                self.selecting_text = true;
                self.sel_anchor_page = Some(page_pt);
            }

            let prev_focus = self.interaction.focused;
            let next_focus = hit.as_ref().and_then(|h| h.form_input);
            if prev_focus != next_focus {
                self.interaction.focused = next_focus;
                self.needs_style_and_layout = true;
                self.needs_repaint = true;
                if let Some(js) = &mut self.js {
                    js.focused_node = next_focus;
                    js.focus_changed = false;
                    if let Some(pf) = prev_focus {
                        let _ = dispatch_dom_event(
                            js,
                            Some(pf),
                            DomEventInit {
                                event_type: String::from("blur"),
                                bubbles: false,
                                ..Default::default()
                            },
                        );
                        let _ = dispatch_dom_event(
                            js,
                            Some(pf),
                            DomEventInit {
                                event_type: String::from("focusout"),
                                bubbles: true,
                                ..Default::default()
                            },
                        );
                    }
                    if let Some(nf) = next_focus {
                        let _ = dispatch_dom_event(
                            js,
                            Some(nf),
                            DomEventInit {
                                event_type: String::from("focus"),
                                bubbles: false,
                                ..Default::default()
                            },
                        );
                        let _ = dispatch_dom_event(
                            js,
                            Some(nf),
                            DomEventInit {
                                event_type: String::from("focusin"),
                                bubbles: true,
                                ..Default::default()
                            },
                        );
                    }
                }
            }
            self.interaction.active = hit.as_ref().map(|h| h.node);
        }

        if let Some(js) = &mut self.js {
            let client_x = (sx - vp_rect.x) / self.zoom;
            let client_y = (sy - vp_rect.y) / self.zoom;
            let btn_num = match button {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
            };
            let _ = dispatch_dom_event(
                js,
                hit.as_ref().map(|h| h.node),
                DomEventInit {
                    event_type: String::from("pointerdown"),
                    client_x,
                    client_y,
                    offset_x: hit.as_ref().map(|h| h.offset_x).unwrap_or(client_x),
                    offset_y: hit.as_ref().map(|h| h.offset_y).unwrap_or(client_y),
                    button: btn_num,
                    buttons: self.mouse_buttons_mask,
                    ctrl_key: mods.ctrl,
                    shift_key: mods.shift,
                    alt_key: mods.alt,
                    bubbles: true,
                    ..Default::default()
                },
            );
            let _ = dispatch_dom_event(
                js,
                hit.as_ref().map(|h| h.node),
                DomEventInit {
                    event_type: String::from("mousedown"),
                    client_x,
                    client_y,
                    offset_x: hit.as_ref().map(|h| h.offset_x).unwrap_or(client_x),
                    offset_y: hit.as_ref().map(|h| h.offset_y).unwrap_or(client_y),
                    button: btn_num,
                    buttons: self.mouse_buttons_mask,
                    ctrl_key: mods.ctrl,
                    shift_key: mods.shift,
                    alt_key: mods.alt,
                    bubbles: true,
                    ..Default::default()
                },
            );
            if js.focus_changed {
                js.focus_changed = false;
                if self.interaction.focused != js.focused_node {
                    self.interaction.focused = js.focused_node;
                    self.needs_style_and_layout = true;
                }
            }
            if js.dom_mutated {
                js.dom_mutated = false;
                self.needs_style_and_layout = true;
            }
            self.needs_repaint = true;
        }
    }

    pub fn handle_mouse_up(
        &mut self,
        vp_rect: Rect,
        button: MouseButton,
        sx: f32,
        sy: f32,
        mods: Modifiers,
        storage: &mut BrowserStorage,
    ) -> TabAction {
        let bit = match button {
            MouseButton::Left => 1,
            MouseButton::Right => 2,
            MouseButton::Middle => 4,
        };
        self.mouse_buttons_mask &= !bit;
        self.interaction.active = None;
        self.selecting_text = false;

        let hit = self.hit_test(vp_rect, sx, sy);
        let mut default_prevented = false;

        if let Some(js) = &mut self.js {
            let client_x = (sx - vp_rect.x) / self.zoom;
            let client_y = (sy - vp_rect.y) / self.zoom;
            let btn_num = match button {
                MouseButton::Left => 0,
                MouseButton::Middle => 1,
                MouseButton::Right => 2,
            };
            let target = hit.as_ref().map(|h| h.node);
            let ox = hit.as_ref().map(|h| h.offset_x).unwrap_or(client_x);
            let oy = hit.as_ref().map(|h| h.offset_y).unwrap_or(client_y);

            let _ = dispatch_dom_event(
                js,
                target,
                DomEventInit {
                    event_type: String::from("pointerup"),
                    client_x,
                    client_y,
                    offset_x: ox,
                    offset_y: oy,
                    button: btn_num,
                    buttons: self.mouse_buttons_mask,
                    ctrl_key: mods.ctrl,
                    shift_key: mods.shift,
                    alt_key: mods.alt,
                    bubbles: true,
                    ..Default::default()
                },
            );
            let _ = dispatch_dom_event(
                js,
                target,
                DomEventInit {
                    event_type: String::from("mouseup"),
                    client_x,
                    client_y,
                    offset_x: ox,
                    offset_y: oy,
                    button: btn_num,
                    buttons: self.mouse_buttons_mask,
                    ctrl_key: mods.ctrl,
                    shift_key: mods.shift,
                    alt_key: mods.alt,
                    bubbles: true,
                    ..Default::default()
                },
            );

            if button == MouseButton::Left && self.selected_text.is_empty() {
                default_prevented = dispatch_dom_event(
                    js,
                    target,
                    DomEventInit {
                        event_type: String::from("click"),
                        client_x,
                        client_y,
                        offset_x: ox,
                        offset_y: oy,
                        button: 0,
                        buttons: self.mouse_buttons_mask,
                        ctrl_key: mods.ctrl,
                        shift_key: mods.shift,
                        alt_key: mods.alt,
                        bubbles: true,
                        ..Default::default()
                    },
                );
            }

            if js.focus_changed {
                js.focus_changed = false;
                if self.interaction.focused != js.focused_node {
                    self.interaction.focused = js.focused_node;
                    self.needs_style_and_layout = true;
                }
            }
            if js.dom_mutated {
                js.dom_mutated = false;
                self.needs_style_and_layout = true;
            }
            self.needs_repaint = true;
        }

        if default_prevented || !self.selected_text.is_empty() {
            return TabAction::None;
        }

        let Some(h) = hit else {
            return TabAction::None;
        };

        if (button == MouseButton::Middle || (button == MouseButton::Left && mods.ctrl))
            && let Some(href) = &h.link_href
            && let Ok(target_url) = self.resolve_base_url.join(href)
        {
            return TabAction::OpenNewTab(target_url);
        }

        if button == MouseButton::Left {
            if let Some(href) = &h.link_href
                && let Ok(target_url) = self.resolve_base_url.join(href)
            {
                self.interaction.visited_hrefs.insert(href.clone());
                self.navigate(target_url, true, storage);
                return TabAction::TitleOrUrlChanged;
            }

            let mut submit_form_node: Option<NodeId> = None;
            if let Some(js) = &mut self.js {
                let mut check_chain = vec![h.node];
                check_chain.extend(js.doc.ancestors(h.node));
                for nid in check_chain {
                    let Some(el) = js.doc.as_element(nid).cloned() else {
                        continue;
                    };
                    if el.tag_name == "input" {
                        let it = el.get_attr("type").unwrap_or("text").to_ascii_lowercase();
                        if it == "checkbox" {
                            if let Some(em) = js.doc.as_element_mut(nid) {
                                em.checked = !em.checked;
                            }
                            let _ = dispatch_dom_event(
                                js,
                                Some(nid),
                                DomEventInit {
                                    event_type: String::from("change"),
                                    bubbles: true,
                                    ..Default::default()
                                },
                            );
                            self.needs_repaint = true;
                        } else if it == "radio" {
                            if let Some(em) = js.doc.as_element_mut(nid) {
                                em.checked = true;
                            }
                            self.needs_repaint = true;
                        } else if it == "submit" {
                            submit_form_node = find_enclosing_form(&js.doc, nid);
                        }
                        break;
                    } else if el.tag_name == "button" {
                        let btype = el.get_attr("type").unwrap_or("submit").to_ascii_lowercase();
                        if btype == "submit" {
                            submit_form_node = find_enclosing_form(&js.doc, nid);
                        }
                        break;
                    }
                }
            }

            if let Some(form_id) = submit_form_node {
                self.submit_html_form(form_id, storage);
                return TabAction::TitleOrUrlChanged;
            }
        }

        TabAction::None
    }

    pub fn handle_char_input(&mut self, ch: char) -> bool {
        let Some(focused_id) = self.interaction.focused else {
            return false;
        };
        let Some(js) = &mut self.js else {
            return false;
        };
        if let Some(el) = js.doc.as_element_mut(focused_id) {
            let it = el.get_attr("type").unwrap_or("text").to_ascii_lowercase();
            if el.tag_name == "textarea"
                || (el.tag_name == "input"
                    && !matches!(it.as_str(), "checkbox" | "radio" | "submit" | "button"))
            {
                el.input_value.push(ch);
                let _ = dispatch_dom_event(
                    js,
                    Some(focused_id),
                    DomEventInit {
                        event_type: String::from("input"),
                        bubbles: true,
                        ..Default::default()
                    },
                );
                self.needs_repaint = true;
                return true;
            }
        }
        false
    }

    pub fn handle_key_down(
        &mut self,
        key: Key,
        code: &str,
        key_code: u32,
        mods: Modifiers,
        storage: &mut BrowserStorage,
    ) -> bool {
        // `Ctrl+C` copies selected webpage text!
        if mods.ctrl && !mods.alt && key == Key::Char('c') && !self.selected_text.is_empty() {
            let _ = self.copy_selected_text();
            return true;
        }

        if let Some(fid) = self.interaction.focused {
            let mut submit_form = None;
            let mut handled = false;
            if let Some(js) = &mut self.js {
                let is_search_textarea_enter = key == Key::Enter
                    && !mods.shift
                    && js.doc.as_element(fid).is_some_and(|el| {
                        el.tag_name == "textarea"
                            && (el.get_attr("role") == Some("combobox")
                                || el.get_attr("rows") == Some("1"))
                    });
                let enclosing_form = if key == Key::Enter {
                    find_enclosing_form(&js.doc, fid)
                } else {
                    None
                };
                let mut blurred_escape = false;
                if let Some(el) = js.doc.as_element_mut(fid) {
                    match key {
                        Key::Backspace => {
                            el.input_value.pop();
                            handled = true;
                        }
                        Key::Enter if el.tag_name == "textarea" => {
                            if is_search_textarea_enter && enclosing_form.is_some() {
                                submit_form = enclosing_form;
                            } else {
                                el.input_value.push('\n');
                            }
                            handled = true;
                        }
                        Key::Enter if el.tag_name == "input" => {
                            submit_form = enclosing_form;
                            handled = true;
                        }
                        Key::Char('c') if mods.ctrl => {
                            if !el.input_value.is_empty() {
                                let _ = Clipboard::set_text(&el.input_value);
                            }
                            return true;
                        }
                        Key::Char('v') if mods.ctrl => {
                            if let Some(clip) = Clipboard::get_text() {
                                el.input_value.push_str(&clip);
                                handled = true;
                            }
                        }
                        Key::Escape => {
                            blurred_escape = true;
                            handled = true;
                        }
                        _ => {}
                    }
                }
                if blurred_escape {
                    self.interaction.focused = None;
                    js.focused_node = None;
                    js.focus_changed = false;
                    let _ = dispatch_dom_event(
                        js,
                        Some(fid),
                        DomEventInit {
                            event_type: String::from("blur"),
                            bubbles: false,
                            ..Default::default()
                        },
                    );
                    let _ = dispatch_dom_event(
                        js,
                        Some(fid),
                        DomEventInit {
                            event_type: String::from("focusout"),
                            bubbles: true,
                            ..Default::default()
                        },
                    );
                    self.needs_style_and_layout = true;
                } else if handled && submit_form.is_none() {
                    let _ = dispatch_dom_event(
                        js,
                        Some(fid),
                        DomEventInit {
                            event_type: String::from("input"),
                            bubbles: true,
                            ..Default::default()
                        },
                    );
                }
            }
            if let Some(form_id) = submit_form {
                self.submit_html_form(form_id, storage);
                return true;
            }
            if handled {
                self.needs_repaint = true;
                return true;
            }
        }

        if let Some(js) = &mut self.js {
            let prevented = dispatch_dom_event(
                js,
                self.interaction.focused,
                DomEventInit {
                    event_type: String::from("keydown"),
                    key: format!("{key:?}"),
                    code: code.to_owned(),
                    key_code,
                    ctrl_key: mods.ctrl,
                    shift_key: mods.shift,
                    alt_key: mods.alt,
                    bubbles: true,
                    ..Default::default()
                },
            );
            if js.focus_changed {
                js.focus_changed = false;
                if self.interaction.focused != js.focused_node {
                    self.interaction.focused = js.focused_node;
                    self.needs_style_and_layout = true;
                    self.needs_repaint = true;
                }
            }
            if js.dom_mutated {
                js.dom_mutated = false;
                self.needs_style_and_layout = true;
                self.needs_repaint = true;
            }
            if prevented {
                return true;
            }
        }

        if !mods.ctrl && !mods.alt {
            match key {
                Key::Down => {
                    self.scroll_by(0.0, 56.0);
                    return true;
                }
                Key::Up => {
                    self.scroll_by(0.0, -56.0);
                    return true;
                }
                Key::PageDown | Key::Space => {
                    let dir = if mods.shift && key == Key::Space { -1.0 } else { 1.0 };
                    self.scroll_by(0.0, dir * self.viewport_h * 0.85);
                    return true;
                }
                Key::PageUp => {
                    self.scroll_by(0.0, -self.viewport_h * 0.85);
                    return true;
                }
                Key::Home => {
                    self.scroll_y = 0.0;
                    self.needs_repaint = true;
                    return true;
                }
                Key::End => {
                    self.scroll_y = self.max_scroll_y();
                    self.needs_repaint = true;
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    fn submit_html_form(&mut self, form_id: NodeId, storage: &mut BrowserStorage) {
        let mut req_opt = None;
        if let Some(js) = &mut self.js {
            let prevented = dispatch_dom_event(
                js,
                Some(form_id),
                DomEventInit {
                    event_type: String::from("submit"),
                    bubbles: true,
                    ..Default::default()
                },
            );
            if prevented {
                if js.dom_mutated {
                    js.dom_mutated = false;
                    self.needs_style_and_layout = true;
                }
                self.needs_repaint = true;
                return;
            }

            let action_attr = js.doc.get_attribute(form_id, "action").unwrap_or_default();
            let method = js
                .doc
                .get_attribute(form_id, "method")
                .unwrap_or_else(|| String::from("GET"))
                .to_ascii_uppercase();

            let Ok(mut target_url) = (if action_attr.is_empty() {
                Ok(self.url.clone())
            } else {
                self.resolve_base_url.join(&action_attr)
            }) else {
                return;
            };

            let mut pairs = Vec::new();
            for nid in js.doc.descendants(form_id) {
                let Some(el) = js.doc.as_element(nid) else {
                    continue;
                };
                if !matches!(el.tag_name.as_str(), "input" | "textarea" | "select") || el.disabled {
                    continue;
                }
                let Some(name) = el.get_attr("name").filter(|n| !n.is_empty()) else {
                    continue;
                };
                let it = el.get_attr("type").unwrap_or("text").to_ascii_lowercase();
                if matches!(it.as_str(), "checkbox" | "radio") && !el.checked {
                    continue;
                }
                if matches!(it.as_str(), "submit" | "button" | "reset") {
                    continue;
                }
                let enc_k = ferrum_net::url::percent_encode_query(name);
                let enc_v = ferrum_net::url::percent_encode_query(&el.input_value);
                pairs.push(format!("{enc_k}={enc_v}"));
            }
            let encoded = pairs.join("&");

            if method == "POST" {
                let mut post_req = HttpRequest::post(
                    target_url,
                    "application/x-www-form-urlencoded",
                    encoded.into_bytes(),
                );
                post_req.initiator_url = Some(self.url.clone());
                req_opt = Some(post_req);
            } else {
                target_url.query = if encoded.is_empty() {
                    None
                } else {
                    Some(encoded)
                };
                let mut get_req = HttpRequest::get(target_url);
                get_req.initiator_url = Some(self.url.clone());
                req_opt = Some(get_req);
            }
        }

        if let Some(req) = req_opt {
            self.send_request(req, true, storage);
        }
    }

    pub fn eval_console_repl(&mut self, expr: &str) {
        let Some(js) = &mut self.js else {
            return;
        };
        js.console.push(ConsoleEntry {
            level: LogLevel::Info,
            text: format!("> {expr}"),
        });
        if let Ok(val) = js.eval_script(expr) {
            let formatted = js.format_console_val(&val, 0);
            js.console.push(ConsoleEntry {
                level: LogLevel::Log,
                text: format!("<- {formatted}"),
            });
            if js.dom_mutated {
                js.dom_mutated = false;
                self.needs_style_and_layout = true;
            }
        }
        self.needs_repaint = true;
    }

    fn stylesheets_use_hover(&self) -> bool {
        for (_, sheet) in &self.stylesheets {
            for r in &sheet.rules {
                for s in &r.selectors {
                    for p in &s.parts {
                        if p.pseudos
                            .iter()
                            .any(|ps| matches!(ps, ferrum_css::selector::PseudoClass::Hover))
                        {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }
}

fn is_inside_inert_subtree(doc: &Document, node: NodeId, skip_noscript: bool) -> bool {
    for anc in doc.ancestors(node) {
        if let Some(el) = doc.as_element(anc) {
            if el.tag_name == "template" || (skip_noscript && el.tag_name == "noscript") {
                return true;
            }
        }
    }
    false
}

fn find_enclosing_form(doc: &Document, start: NodeId) -> Option<NodeId> {
    for anc in doc.ancestors(start) {
        if doc.as_element(anc).map(|e| e.tag_name.as_str()) == Some("form") {
            return Some(anc);
        }
    }
    None
}
