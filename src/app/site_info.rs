use super::*;
use crate::ui::site_info::{Panel, Removal, Screen};
use ferrum_net::SiteDataScope;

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
                let task = std::thread::Builder::new()
                    .name("site-data".to_owned())
                    .spawn(move || match change {
                        Removal::CookiesAndStorage => {
                            let cookies = http.cookies.clear_scope(&target);
                            http.client_hints.clear_scope(&target);
                            let stored = clear(&target);
                            cookies && stored
                        }
                        Removal::Cache => {
                            if target.domain().is_none() {
                                http.http3.clear()
                            }
                            http.cache.clear_scope(&target)
                        }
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
