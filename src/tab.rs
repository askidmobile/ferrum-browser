//! Browser Tab state & full asynchronous Page Pipeline:
//! Navigation -> Network Worker Threads -> HTML5 -> CSS3 -> JS/Wasm/WebGL -> Layout -> Paint.

use crate::pages::{generate_error_page, generate_internal_page, generate_view_source_page};
use crate::storage::BrowserStorage;
use ferrum_css::{
    compute_styles, parse_stylesheet, ComputedStyle, InteractionState, MediaViewport, Stylesheet,
};
use ferrum_html::{parse_html, Document, NodeId};
use ferrum_image::{decode_image, RgbaImage};
use ferrum_js::{dispatch_dom_event, ConsoleEntry, DomEventInit, JsRuntime, LogLevel};
use ferrum_layout::{
    build_layout_tree, hit_test_webpage, paint_webpage, HitResult, LayoutContext, LayoutTree,
    PaintWebpageParams, Rect, SearchMatch,
};
use ferrum_net::{HttpClient, HttpRequest, HttpResponse, Url};
use ferrum_platform::{Clipboard, CursorIcon, Key, Modifiers, MouseButton};
use ferrum_render::{FontSystem, Painter};
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

#[derive(Debug, Clone)]
pub struct NetLogEntry {
    pub method: String,
    pub url: String,
    pub status: u16,
    pub content_type: String,
    pub size_bytes: usize,
    pub duration_ms: u64,
}

enum NetResourceKind {
    MainDocument { push_history: bool },
    ViewSourceDocument { original_url: String },
    Stylesheet { order_idx: usize },
    ExternalScript,
    Image { raw_src: String },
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
    pub raw_html: String,
    pub favicon: Option<RgbaImage>,

    pub history: Vec<Url>,
    pub history_idx: usize,

    pub http: HttpClient,
    tx: Sender<NetWorkerMsg>,
    rx: Receiver<NetWorkerMsg>,
    pub nav_generation: u64,
    pub pending_requests: usize,
    pub net_logs: Vec<NetLogEntry>,

    pub stylesheets: Vec<(usize, Stylesheet)>,
    pub styles: HashMap<NodeId, ComputedStyle>,
    pub images: HashMap<String, RgbaImage>,
    pub svg_cache: HashMap<(NodeId, u32, u32), RgbaImage>,
    pub layout: Option<LayoutTree>,
    pub js: Option<JsRuntime>,

    pub interaction: InteractionState,
    pub hovered_link: Option<String>,
    pub mouse_buttons_mask: i32,

    pub scroll_x: f32,
    pub scroll_y: f32,
    pub zoom: f32,
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub dark_mode: bool,
    pub js_enabled: bool,

    pub search_matches: Vec<SearchMatch>,
    pub active_match: Option<usize>,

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
            raw_html: String::new(),
            favicon: None,
            history: Vec::new(),
            history_idx: 0,
            http,
            tx,
            rx,
            nav_generation: 0,
            pending_requests: 0,
            net_logs: Vec::new(),
            stylesheets: Vec::new(),
            styles: HashMap::new(),
            images: HashMap::new(),
            svg_cache: HashMap::new(),
            layout: None,
            js: None,
            interaction: InteractionState::default(),
            hovered_link: None,
            mouse_buttons_mask: 0,
            scroll_x: 0.0,
            scroll_y: 0.0,
            zoom,
            viewport_w: viewport_w.max(200.0),
            viewport_h: viewport_h.max(200.0),
            dark_mode,
            js_enabled,
            search_matches: Vec::new(),
            active_match: None,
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

    pub fn stop_loading(&mut self) {
        self.nav_generation = self.nav_generation.wrapping_add(1);
        self.pending_requests = 0;
        self.needs_repaint = true;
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

        self.nav_generation = self.nav_generation.wrapping_add(1);
        self.pending_requests = 0;
        self.net_logs.clear();
        self.stylesheets.clear();
        self.styles.clear();
        self.images.clear();
        self.svg_cache.clear();
        self.layout = None;
        self.hovered_link = None;
        self.interaction = InteractionState::default();
        self.scroll_x = 0.0;
        self.scroll_y = 0.0;
        self.search_matches.clear();
        self.active_match = None;
        self.url = url.clone();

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
                self.dark_mode,
            );
            self.net_logs.push(NetLogEntry {
                method: String::from("INTERNAL"),
                url: url.to_string(),
                status: 200,
                content_type: String::from("text/html"),
                size_bytes: html.len(),
                duration_ms: 0,
            });
            self.install_html_document(url.clone(), html, Some(title), storage);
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
                    self.dark_mode,
                );
                let vs_html =
                    generate_view_source_page(&inner_url.to_string(), &raw_html, self.dark_mode);
                self.install_html_document(
                    url,
                    vs_html,
                    Some(format!("view-source:{inner_url}")),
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

        // 3. `javascript:...` bookmarklet / link execution
        if url.scheme == "javascript" {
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
        storage: &mut BrowserStorage,
    ) {
        self.url = final_url.clone();
        self.raw_html = html.clone();
        self.stylesheets.clear();
        self.svg_cache.clear();

        let doc = parse_html(&html);
        let mut style_order = 0usize;
        let mut external_css: Vec<(usize, Url)> = Vec::new();
        let mut scripts: Vec<(Option<Url>, String)> = Vec::new();
        let mut image_urls: Vec<(String, Url)> = Vec::new();
        let mut favicon_url: Option<Url> = None;

        for nid in doc.descendants(doc.root()) {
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
                            if let Ok(u) = final_url.join(imp) {
                                style_order += 1;
                                external_css.push((style_order, u));
                            }
                        }
                        self.stylesheets.push((style_order, sheet));
                    }
                }
                "link" => {
                    let rel = el.get_attr("rel").unwrap_or("").to_ascii_lowercase();
                    if let Some(href) = el.get_attr("href") {
                        if rel.contains("stylesheet") {
                            if let Ok(u) = final_url.join(href) {
                                style_order += 1;
                                external_css.push((style_order, u));
                            }
                        } else if rel.contains("icon") && favicon_url.is_none() {
                            favicon_url = final_url.join(href).ok();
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
                        if let Some(src) = el.get_attr("src") {
                            if let Ok(u) = final_url.join(src) {
                                scripts.push((Some(u), String::new()));
                            }
                        } else {
                            let code = doc.text_content(nid);
                            if !code.trim().is_empty() {
                                scripts.push((None, code));
                            }
                        }
                    }
                }
                "img" => {
                    if let Some(src) = el.get_attr("src").filter(|s| !s.trim().is_empty()) {
                        if let Ok(u) = final_url.join(src) {
                            image_urls.push((src.to_owned(), u));
                        }
                    }
                }
                _ => {}
            }
        }

        let mut rt = JsRuntime::new(doc, final_url.clone(), self.http.clone());
        rt.viewport_size = (self.viewport_w / self.zoom, self.viewport_h / self.zoom);

        if self.js_enabled {
            for (ext_opt, inline_code) in scripts {
                if let Some(script_url) = ext_opt {
                    self.spawn_net_task(HttpRequest::get(script_url), NetResourceKind::ExternalScript);
                } else {
                    let _ = rt.eval_script(&inline_code);
                }
            }
            // Fire `DOMContentLoaded` and `load` events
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

        self.title = rt
            .doc
            .title()
            .or(fallback_title)
            .unwrap_or_else(|| final_url.to_string());

        self.js = Some(rt);

        // Kick off concurrent subresource fetches
        for (order_idx, css_url) in external_css {
            self.spawn_net_task(
                HttpRequest::get(css_url),
                NetResourceKind::Stylesheet { order_idx },
            );
        }
        for (raw_src, img_url) in image_urls.into_iter().take(64) {
            self.spawn_net_task(
                HttpRequest::get(img_url),
                NetResourceKind::Image { raw_src },
            );
        }
        if matches!(final_url.scheme.as_str(), "http" | "https") {
            let fav = favicon_url.or_else(|| final_url.join("/favicon.ico").ok());
            if let Some(fu) = fav {
                self.spawn_net_task(HttpRequest::get(fu), NetResourceKind::Favicon);
            }
        }

        storage.record_visit(&self.title, &self.url.to_string());
        if let Some(frag) = final_url.fragment.clone() {
            self.needs_style_and_layout = true;
            let mut tmp_fonts = FontSystem::new();
            self.ensure_layout(&mut tmp_fonts);
            self.scroll_to_fragment(&frag);
        }

        self.needs_style_and_layout = true;
        self.needs_repaint = true;
    }

    /// Polls network workers and ticks JS timers / 60 FPS `requestAnimationFrame`.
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
                    let final_url = resp.final_url.clone();
                    if push_history && let Some(last) = self.history.get_mut(self.history_idx) {
                        *last = final_url.clone();
                    }
                    let ctype = resp.content_type().unwrap_or("").to_ascii_lowercase();
                    if ctype.starts_with("image/") {
                        if let Ok(img) = decode_image(&resp.body) {
                            let u_str = final_url.to_string();
                            self.images.insert(u_str.clone(), img);
                            let html = format!(
                                "<html><body style=\"margin:0;display:flex;justify-content:center;align-items:center;background:#0f1117;min-height:100vh;\"><img src=\"{u_str}\"></body></html>"
                            );
                            self.install_html_document(final_url, html, None, storage);
                        }
                    } else {
                        let html = resp.text();
                        self.install_html_document(final_url, html, None, storage);
                    }
                    action = TabAction::TitleOrUrlChanged;
                }
                (NetResourceKind::MainDocument { .. }, Err(err)) => {
                    self.net_logs.push(NetLogEntry {
                        method: msg.req_method,
                        url: msg.req_url.clone(),
                        status: 0,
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
                        storage,
                    );
                    action = TabAction::TitleOrUrlChanged;
                }
                (NetResourceKind::ViewSourceDocument { original_url }, Err(err)) => {
                    let err_html = generate_error_page(&original_url, &err, self.dark_mode);
                    let u = self.url.clone();
                    self.install_html_document(u, err_html, None, storage);
                }
                (NetResourceKind::Stylesheet { order_idx }, Ok(resp)) => {
                    self.record_net_log(&msg.req_method, &resp);
                    if resp.status < 400 {
                        let css_text = resp.text();
                        let sheet = parse_stylesheet(&css_text);
                        self.stylesheets.push((order_idx, sheet));
                        self.stylesheets.sort_by_key(|(ord, _)| *ord);
                        self.needs_style_and_layout = true;
                    }
                }
                (NetResourceKind::ExternalScript, Ok(resp)) => {
                    self.record_net_log(&msg.req_method, &resp);
                    if self.js_enabled && resp.status < 400 {
                        let code = resp.text();
                        if let Some(js) = &mut self.js {
                            let _ = js.eval_script(&code);
                            if js.dom_mutated {
                                js.dom_mutated = false;
                                self.needs_style_and_layout = true;
                            }
                        }
                    }
                }
                (NetResourceKind::Image { raw_src }, Ok(resp)) => {
                    self.record_net_log(&msg.req_method, &resp);
                    if resp.status < 400
                        && let Ok(img) = decode_image(&resp.body)
                    {
                        if let Some(js) = &mut self.js {
                            js.images.insert(raw_src.clone(), img.clone());
                        }
                        self.images.insert(raw_src, img);
                        self.needs_style_and_layout = true;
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

        // 2. Tick JS timers & 60 FPS `requestAnimationFrame`
        let mut js_nav: Option<String> = None;
        let mut js_reload = false;
        let mut js_scroll: Option<(f32, f32)> = None;
        if let Some(js) = &mut self.js {
            js.viewport_size = (self.viewport_w / self.zoom, self.viewport_h / self.zoom);
            js.scroll_pos = (self.scroll_x / self.zoom, self.scroll_y / self.zoom);

            if js.tick_timers_and_raf() {
                self.needs_repaint = true;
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
            if let Ok(target) = self.url.join(&nav_str) {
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
        if !self.needs_style_and_layout && self.layout.is_some() {
            return;
        }
        let Some(js) = &mut self.js else {
            return;
        };

        let css_vp = MediaViewport {
            width: (self.viewport_w / self.zoom).max(120.0),
            height: (self.viewport_h / self.zoom).max(120.0),
            dark_mode: self.dark_mode,
        };
        let ordered_sheets: Vec<Stylesheet> =
            self.stylesheets.iter().map(|(_, s)| s.clone()).collect();

        self.styles = compute_styles(&js.doc, &ordered_sheets, css_vp, &self.interaction);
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

    pub fn scroll_by(&mut self, dx: f32, dy: f32) {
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
                    js.doc
                        .as_element(id)
                        .and_then(|e| e.get_attr("name"))
                        == Some(frag)
                })
            })
        });
        if let (Some(nid), Some(lt)) = (target_node, &self.layout)
            && let Some(r) = lt.node_bounds.get(&nid)
        {
            self.scroll_y = (r.y * self.zoom - 16.0).max(0.0);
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

    pub fn paint(&mut self, painter: &mut Painter, fonts: &mut FontSystem, vp_rect: Rect) {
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
                    search_matches: &self.search_matches,
                    active_match_idx: self.active_match,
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
        hit_test_webpage(
            &js.doc,
            layout,
            vp_rect,
            screen_x,
            screen_y,
            self.scroll_x,
            self.scroll_y,
            self.zoom,
        )
    }

    pub fn handle_mouse_move(
        &mut self,
        vp_rect: Rect,
        sx: f32,
        sy: f32,
        mods: Modifiers,
    ) -> CursorIcon {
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
            // Only force full style cascade if stylesheets actually use `:hover`
            if self.stylesheets_use_hover() {
                self.needs_style_and_layout = true;
            }
            self.needs_repaint = true;
        }

        let next_link = hit
            .as_ref()
            .and_then(|h| h.link_href.as_ref())
            .map(|href| self.url.join(href).map(|u| u.to_string()).unwrap_or_else(|_| href.clone()));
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
            let next_focus = hit.as_ref().and_then(|h| h.form_input);
            if self.interaction.focused != next_focus {
                self.interaction.focused = next_focus;
                self.needs_style_and_layout = true;
                self.needs_repaint = true;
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

            if button == MouseButton::Left {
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

            if js.dom_mutated {
                js.dom_mutated = false;
                self.needs_style_and_layout = true;
            }
            self.needs_repaint = true;
        }

        if default_prevented {
            return TabAction::None;
        }

        let Some(h) = hit else {
            return TabAction::None;
        };

        // Middle-click or Ctrl+Left-click on `<a href>` opens in a new tab!
        if (button == MouseButton::Middle || (button == MouseButton::Left && mods.ctrl))
            && let Some(href) = &h.link_href
            && let Ok(target_url) = self.url.join(href)
        {
            return TabAction::OpenNewTab(target_url);
        }

        if button == MouseButton::Left {
            // 1. `<a href="...">` navigation
            if let Some(href) = &h.link_href
                && let Ok(target_url) = self.url.join(href)
            {
                self.interaction.visited_hrefs.insert(href.clone());
                self.navigate(target_url, true, storage);
                return TabAction::TitleOrUrlChanged;
            }

            // 2. Checkbox / Radio / Form Submit button handling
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
        // Focused HTML `<input>` / `<textarea>` editing
        if let Some(fid) = self.interaction.focused {
            let mut submit_form = None;
            let mut handled = false;
            if let Some(js) = &mut self.js
                && let Some(el) = js.doc.as_element_mut(fid)
            {
                match key {
                    Key::Backspace => {
                        el.input_value.pop();
                        handled = true;
                    }
                    Key::Enter if el.tag_name == "textarea" => {
                        el.input_value.push('\n');
                        handled = true;
                    }
                    Key::Enter if el.tag_name == "input" => {
                        submit_form = find_enclosing_form(&js.doc, fid);
                        handled = true;
                    }
                    Key::Char('v') if mods.ctrl => {
                        if let Some(clip) = Clipboard::get_text() {
                            el.input_value.push_str(&clip);
                            handled = true;
                        }
                    }
                    Key::Escape => {
                        self.interaction.focused = None;
                        handled = true;
                    }
                    _ => {}
                }
                if handled && submit_form.is_none() {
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

        // Dispatch JS `keydown` event to page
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
            if js.dom_mutated {
                js.dom_mutated = false;
                self.needs_style_and_layout = true;
                self.needs_repaint = true;
            }
            if prevented {
                return true;
            }
        }

        // Default page scrolling keys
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
                self.url.join(&action_attr)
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
                req_opt = Some(HttpRequest::post(
                    target_url,
                    "application/x-www-form-urlencoded",
                    encoded.into_bytes(),
                ));
            } else {
                target_url.query = if encoded.is_empty() {
                    None
                } else {
                    Some(encoded)
                };
                req_opt = Some(HttpRequest::get(target_url));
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

fn find_enclosing_form(doc: &Document, start: NodeId) -> Option<NodeId> {
    for anc in doc.ancestors(start) {
        if doc.as_element(anc).map(|e| e.tag_name.as_str()) == Some("form") {
            return Some(anc);
        }
    }
    None
}
