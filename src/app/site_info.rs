use super::*;
use crate::ui::site_info::{Panel, Removal, Screen};
use ferrum_net::{HttpClient, SiteDataScope};

pub(super) struct Cleanup {
    scope: SiteDataScope,
    change: Removal,
    task: std::thread::JoinHandle<bool>,
}
impl BrowserApp {
    pub(super) fn toggle_site_info(&mut self) {
        self.show_site_info = !self.show_site_info;
        self.needs_redraw = true;
        self.panel = self.show_site_info.then(|| {
            Panel::open(
                self.cur_tab(),
                &self.http,
                &self.storage,
                self.cleanup.is_some(),
            )
        });
        self.suggestions.clear();
        self.selected_suggestion = None;
        self.focus = ActiveFocus::Page;
    }
    pub(super) fn check_panel(&mut self) {
        if !self.show_site_info
            || self
                .panel
                .as_ref()
                .is_none_or(|panel| !panel.valid(self.cur_tab()))
        {
            if self.show_site_info {
                self.needs_redraw = true
            }
            self.show_site_info = false;
            self.panel = None;
        }
    }
    pub(super) fn finish_cleanup(&mut self, shutdown: bool) {
        if !shutdown
            && !self
                .cleanup
                .as_ref()
                .is_some_and(|job| job.task.is_finished())
        {
            return;
        }
        if let Some(job) = self.cleanup.take() {
            let success = job.task.join().unwrap_or(false);
            if !shutdown && let Some(panel) = &mut self.panel {
                panel.refresh(&self.http, &self.storage);
                panel.set(if panel.scope.as_ref() != Some(&job.scope) {
                    Screen::Info
                } else if success {
                    Screen::Done(job.change)
                } else {
                    Screen::Failed
                });
                self.needs_redraw = true;
            }
        }
    }
    pub(super) fn handle_panel_click(
        &mut self,
        button: MouseButton,
        x: f32,
        y: f32,
        window: &mut PlatformWindow,
    ) {
        self.check_panel();
        let Some(panel) = &mut self.panel else { return };
        // Do not accept a second queued input until the corresponding
        // confirmation screen has actually been shown to the user.
        if button != MouseButton::Left || !panel.painted || self.cleanup.is_some() {
            return;
        }
        let cl = &self.chrome_layout;
        if !panel.button(cl, x, y) {
            return;
        }
        self.needs_redraw = true;
        let Some(scope) = panel.scope.clone() else {
            self.navigate_active_from_string("about:settings", window);
            return;
        };
        match panel.screen {
            Screen::Busy => {}
            Screen::Confirm(change) => {
                if cl.site_info_cancel.contains(x, y) {
                    panel.set(Screen::Info);
                    return;
                }
                if !cl.site_info_confirm.contains(x, y) {
                    return;
                }
                let target = scope.clone();
                let http = self.http.clone();
                let clear = self.storage.local_data_cleanup();
                let cache_scope = self.storage.resource_cache_scope();
                let task = std::thread::Builder::new()
                    .name("site-data".to_owned())
                    .spawn(move || {
                        apply_site_removal(change, &http, cache_scope, &target, clear)
                    });
                match task {
                    Ok(task) => {
                        self.cleanup = Some(Cleanup {
                            scope,
                            change,
                            task,
                        });
                        panel.set(Screen::Busy);
                    }
                    Err(_) => panel.set(Screen::Failed),
                }
            }
            _ => {
                panel.set(Screen::Confirm(if cl.site_info_clear_btn.contains(x, y) {
                    Removal::CookiesAndStorage
                } else {
                    Removal::Cache
                }));
            }
        }
    }
}

/// Applies one site-data removal across every cache layer, including the
/// processed-resource cache. `clear` removes local storage/IndexedDB/Cache API
/// data (the `CookiesAndStorage` flow); the `Cache` flow only drops HTTP and
/// processed resources.
fn apply_site_removal(
    change: Removal,
    http: &HttpClient,
    cache_scope: u64,
    target: &SiteDataScope,
    clear: impl FnOnce(&SiteDataScope) -> bool,
) -> bool {
    match change {
        Removal::CookiesAndStorage => {
            let cookies = http.cookies.clear_scope(target);
            http.client_hints.clear_scope(target);
            crate::resource_cache::clear_origin(cache_scope, target);
            crate::resource_cache_host::clear_origin(cache_scope, target);
            let stored = clear(target);
            cookies && stored
        }
        Removal::Cache => {
            crate::resource_cache::clear_origin(cache_scope, target);
            crate::resource_cache_host::clear_origin(cache_scope, target);
            if target.domain().is_none() {
                http.http3.clear()
            }
            http.cache.clear_scope(target)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource_cache;
    use ferrum_net::Url;

    fn tiny_image() -> ferrum_image::ImageResource {
        ferrum_image::ImageResource::from(ferrum_image::RgbaImage::new(1, 1))
    }

    fn seed(scope: u64, url: &str) {
        let body = b"img";
        let digest = resource_cache::content_digest(body);
        resource_cache::store_image(
            scope,
            resource_cache::scope_generation(scope),
            url,
            resource_cache::variant_tag(&digest, body.len()),
            digest,
            body.len(),
            &tiny_image(),
        );
    }

    #[test]
    fn site_removal_clears_processed_entries_for_both_flows() {
        let _guard = resource_cache::test_lock();
        let scope = resource_cache::ephemeral_scope();
        let a = SiteDataScope::site(&Url::parse("https://a.example.com/").unwrap()).unwrap();
        let other = "https://b.example.org/x.png";
        for change in [Removal::Cache, Removal::CookiesAndStorage] {
            seed(scope, "https://a.example.com/x.png");
            seed(scope, "https://sub.a.example.com/y.png");
            seed(scope, other);
            let http = HttpClient::new();
            let ok = apply_site_removal(change, &http, scope, &a, |_| true);
            if matches!(change, Removal::CookiesAndStorage) {
                assert!(ok);
            }
            let stats = resource_cache::stats_for_scope(scope);
            assert_eq!(stats.entries, 1, "only the other origin survives");
            assert!(stats.bytes > 0);
            resource_cache::clear_scope(scope);
        }
    }
}
