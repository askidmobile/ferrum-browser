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
    failed: HashSet<String>,
    original: HashMap<String, String>,
    aliases: HashMap<String, Vec<String>>,
    bytes: usize,
}

impl Tab {
    /// Cancels pending lazy/in-flight image scheduling while preserving
    /// decoded-image byte accounting for images retained in `self.images`.
    pub(super) fn stop_image_loading(&mut self) {
        self.image_queue.lazy.clear();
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
                continue;
            }
            if lazy && !js.image_requested_decode(id) {
                if selected.is_some() {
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

    fn start_image(&mut self, id: NodeId) {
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
        let resolved = self.resolve_base_url.join_subresource(&selection.source).ok();
        if resolved.is_none() && js.console.len() < 512 {
            js.console.push(ConsoleEntry {
                level: LogLevel::Warn,
                text: format!(
                    "Image URL parse failed: {}",
                    selection.source.chars().take(160).collect::<String>()
                ),
            });
        }
        let url = resolved.filter(|u| {
            let scheme_ok = matches!(u.scheme.as_str(), "http" | "https" | "data" | "blob")
                || u.scheme == "file" && self.url.allows_navigation_to(u);
            if !scheme_ok {
                return false;
            }
            let csp_ok = self
                .csp
                .as_ref()
                .is_none_or(|p| p.allows_url("img-src", &self.url, u));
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
        if url.scheme == "data" {
            let decoded = match self.http.send(HttpRequest::get(url.clone())) {
                Ok(resp) => match decode_image(&resp.body) {
                    Ok(img) => Some(ImageResource::from(img)),
                    Err(err) => {
                        if js.console.len() < 512 {
                            js.console.push(ConsoleEntry {
                                level: LogLevel::Warn,
                                text: format!("Data image decode failed: {err}"),
                            });
                        }
                        None
                    }
                },
                Err(err) => {
                    if js.console.len() < 512 {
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
            let decoded = match js.lookup_blob_bytes(&url) {
                Some(bytes) => match decode_image(&bytes) {
                    Ok(img) => Some(ImageResource::from(img)),
                    Err(err) => {
                        if js.console.len() < 512 {
                            js.console.push(ConsoleEntry {
                                level: LogLevel::Warn,
                                text: format!("Image decode failed ({url}): {err}"),
                            });
                        }
                        None
                    }
                },
                None => {
                    if js.console.len() < 512 {
                        js.console.push(ConsoleEntry {
                            level: LogLevel::Warn,
                            text: format!("Blob image not found: {url}"),
                        });
                    }
                    None
                }
            };
            self.decoded_image(raw_src, decoded);
            return;
        }
        // .src returns an absolute URL even when markup used a relative
        // path. Match those requests before enqueueing a second download.
        if url.scheme != "data" {
            let key = selection.absolute_key(url.to_string());
            if let Some(original) = self.image_queue.original.get(&key) {
                if let Some(image) = self.images.get(original).cloned() {
                    js.view.invalidate();
                    js.images.insert(raw_src.clone(), image.clone());
                    self.images.insert(raw_src, image);
                    self.needs_style_and_layout = true;
                    self.needs_repaint = true;
                    js.finish_image(id, true);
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

    pub(super) fn decoded_image(&mut self, raw_src: String, image: Option<ImageResource>) {
        // Account for the decoded pixels, not the compressed response length.
        // Full-resolution pixels are shared by layout, scripting and painting.
        let image = image.filter(|img| {
            self.image_queue.bytes.saturating_add(img.data.len()) <= 384 * 1024 * 1024
        });
        let success = image.is_some();
        for alias in self
            .image_queue
            .aliases
            .remove(&raw_src)
            .unwrap_or_default()
        {
            if let Some(image) = image.as_ref() {
                self.images.insert(alias.clone(), image.clone());
                if let Some(js) = &mut self.js {
                    js.view.invalidate();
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
            if let Some(old) = self.images.insert(raw_src.clone(), image.clone()) {
                self.image_queue.bytes = self.image_queue.bytes.saturating_sub(old.data.len());
            }
            self.image_queue.bytes += image.data.len();
            self.needs_style_and_layout = true;
            self.needs_repaint = true;
            self.image_queue.failed.remove(&raw_src);
            if let Some(js) = &mut self.js {
                js.view.invalidate();
                js.images.insert(raw_src.clone(), image);
            }
        } else {
            self.image_queue.failed.insert(raw_src.clone());
        }
        if let Some(js) = &mut self.js {
            js.finish_image_url(&raw_src, success);
        }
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

        tab.stop_loading();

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
}
