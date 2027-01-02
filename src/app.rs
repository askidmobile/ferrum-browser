//! Root `BrowserApp` state machine coordinating multi-tab browsing, Omnibox autocomplete,
//! keyboard shortcuts, scrollbar dragging, text selection, right-click context menus,
//! site-info security popups, Find-in-Page, DevTools, and 60 FPS rendering.

mod fullscreen;
mod menu;
mod site_info;

use crate::storage::BrowserStorage;
use crate::tab::{Tab, TabAction};
use crate::ui::{
    paint_browser_chrome, paint_hovered_link_pill, paint_scrollbar, ActiveFocus, ChromeLayout,
    ChromeRenderState, ContextMenu, ContextMenuAction, DevToolsTab, TextInput,
};
use ferrum_net::{HttpClient, Url};
use ferrum_platform::{
    Clipboard, CursorIcon, Key, Modifiers, MouseButton, PlatformWindow, WheelScrollSetting,
    WindowEvent, WindowWaker,
};
use ferrum_render::{FontSystem, Painter};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// OS-aware mouse wheel speed model (`SPI_GETWHEELSCROLLLINES` = 100 CSS px/notch
/// at Windows default 3 lines, plus `WHEEL_PAGESCROLL`) with fast-flick velocity
/// acceleration (`1.0×..2.5×` when consecutive notches arrive `< 45ms` apart).
#[derive(Clone, Debug)]
pub struct WheelSpeedModel {
    setting: WheelScrollSetting,
    override_setting: Option<WheelScrollSetting>,
    last_refresh: Option<Instant>,
    last_notch_at: Option<Instant>,
    last_dir: i8,
    streak: u32,
    remainder_y: f32,
}

impl Default for WheelSpeedModel {
    fn default() -> Self {
        Self {
            setting: ferrum_platform::wheel_scroll_setting(),
            override_setting: None,
            last_refresh: Some(Instant::now()),
            last_notch_at: None,
            last_dir: 0,
            streak: 0,
            remainder_y: 0.0,
        }
    }
}

impl WheelSpeedModel {
    /// CSS pixels scrolled per single OS line (`3 lines * 33.3333 px = 100 px/notch`).
    pub const PX_PER_LINE: f32 = 100.0 / 3.0;
    pub const FLICK_WINDOW_MS: u128 = 45;
    /// Idle gap after which fractional subpixel wheel remainder resets cleanly.
    pub const REMAINDER_RESET_MS: u128 = 300;

    pub fn set_override(&mut self, setting: Option<WheelScrollSetting>) {
        self.override_setting = setting;
    }

    pub fn setting(&mut self, now: Instant) -> WheelScrollSetting {
        if let Some(s) = self.override_setting {
            return s;
        }
        if self
            .last_refresh
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(2))
        {
            self.setting = ferrum_platform::wheel_scroll_setting();
            self.last_refresh = Some(now);
        }
        self.setting
    }

    /// Converts signed vertical wheel notches (positive = scroll down) into CSS
    /// pixel travel using the OS scroll-lines setting and fast-flick velocity curve.
    pub fn scale_vertical_delta(&mut self, notches: f32, viewport_h: f32, now: Instant) -> f32 {
        if notches == 0.0 || !notches.is_finite() {
            return 0.0;
        }
        let base = match self.setting(now) {
            WheelScrollSetting::Lines(0) => return 0.0,
            WheelScrollSetting::Lines(n) => (n as f32) * Self::PX_PER_LINE,
            WheelScrollSetting::Page => (viewport_h * 0.85).round().max(100.0),
        };
        let dir: i8 = if notches > 0.0 { 1 } else { -1 };
        let elapsed_ms = self
            .last_notch_at
            .map(|t| now.saturating_duration_since(t).as_millis());
        if (self.last_dir != 0 && self.last_dir != dir)
            || elapsed_ms.is_some_and(|ms| ms >= Self::REMAINDER_RESET_MS)
        {
            self.remainder_y = 0.0;
        }
        let rapid = self.last_dir == dir
            && elapsed_ms.is_some_and(|ms| ms < Self::FLICK_WINDOW_MS);
        if rapid {
            self.streak = (self.streak + 1).min(6);
        } else {
            self.streak = 0;
        }
        self.last_notch_at = Some(now);
        self.last_dir = dir;
        let accel = (1.0 + (self.streak as f32) * 0.25).min(2.5);
        let total = notches * base * accel + self.remainder_y;
        let quantized = total.round();
        self.remainder_y = total - quantized;
        quantized
    }
}

/// Base ID namespace for host-allocated rebound popup handles so they never
/// collide with per-renderer `NEXT_POPUP_ID` sequences (`1..`) while remaining
/// exact IEEE 754 `f64` integers (`< 2^53`).
const REBOUND_POPUP_ID_BASE: u64 = 1u64 << 48;

pub struct BrowserApp {
    threaded: bool,
    ui_wake: Arc<OnceLock<WindowWaker>>,
    retiring: Vec<std::thread::JoinHandle<()>>,
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    fullscreen: Option<fullscreen::Session>,
    window_focused: bool,
    window_visible: bool,
    pub closed_tabs: Vec<Url>,
    next_tab_id: u32,
    next_rebound_popup_id: u64,

    pub storage: BrowserStorage,
    pub profile_manager: crate::profile::ProfileManager,
    pub download_manager: crate::downloads::DownloadManager,
    pub tab_groups: Vec<crate::tabs_meta::TabGroup>,
    next_group_id: u64,
    pub http: HttpClient,
    pub fonts: FontSystem,
    pub painter: Painter,
    pub chrome_layout: ChromeLayout,

    pub omnibox: TextInput,
    pub find_input: TextInput,
    pub repl_input: TextInput,
    pub focus: ActiveFocus,

    pub suggestions: Vec<(String, String)>,
    pub selected_suggestion: Option<usize>,

    pub show_find: bool,
    pub show_devtools: bool,
    pub show_site_info: bool,
    panel: Option<crate::ui::site_info::Panel>,
    cleanup: Option<site_info::Cleanup>,
    pub context_menu: Option<ContextMenu>,
    pending_page_menu: Option<menu::PageMenuGesture>,
    page_menu_serial: u64,
    native_button: Option<MouseButton>,
    page_pressed_buttons: u8,
    menu_keys: Vec<Key>,
    settings_saved: bool,
    pub devtools_tab: DevToolsTab,
    pub devtools_console: crate::ui::console::DevToolsConsoleStore,
    pub devtools_network: crate::ui::network::DevToolsNetworkStore,
    pub perf_state: crate::ui::perf::AppPerfState,
    pub devtools_sources: crate::ui::sources::DevToolsSourcesStore,
    pub devtools_app: crate::ui::application::DevToolsAppStore,
    pub devtools_a11y: crate::ui::a11y_panel::DevToolsA11yStore,
    pub remote_debug: Option<crate::remote_debug::LiveDebugBridge>,
    pub pending_password_prompt: Option<crate::storage::passwords::PasswordPrompt>,
    pub autofill_suggestion: Option<(String, String)>,

    pub mouse_pos: (f32, f32),
    pub dragging_scrollbar: Option<f32>,
    pub dragging_console_scrollbar: Option<f32>,
    pub dragging_omnibox: bool,
    pub dragging_repl: bool,
    pub should_quit: bool,
    pub needs_redraw: bool,
    gpu_video_overlay: bool,
    top_chrome_dirty: bool,
    last_present_sig: Option<(u32, u32, u32, u64, u32, usize, u8)>,
    last_present_scrollbar: (u32, Option<u32>, bool),
    last_present_hovered_link: Option<String>,
    presented_vp_state: Option<(u32, u64, (u32, u32, u32, u32), u64)>,
    vp_underlays: Vec<(ferrum_platform::PixelBox, Vec<u32>)>,
    os_wheel_enabled: bool,
    wheel_speed: WheelSpeedModel,
    start_time: Instant,
    last_loading_redraw: Instant,
    last_telemetry_redraw: Instant,
    caret_epoch: Instant,
    last_caret_on: bool,
    last_focused_node: Option<ferrum_html::NodeId>,
    last_effective_reduced_motion: bool,
    last_reduced_motion_check: Option<Instant>,
    last_cache_focus: Option<(u32, u64, String)>,
}

impl BrowserApp {
    pub fn new(width: u32, height: u32, initial_url_arg: Option<&str>) -> Self {
        let mgr = crate::profile::ProfileManager::default();
        let pid = crate::profile::ProfileId::default_profile();
        let pdir = mgr.profile_dir(&pid);
        let storage = BrowserStorage::load_for_profile(pid, pdir.clone());
        let http = HttpClient::with_persistent_profile(&pdir);
        let mut app = Self::with_profile(width, height, initial_url_arg, storage, http, false);
        app.profile_manager = mgr;
        app
    }

    /// A standalone session for tests. Never opens the user's profile or disk cache.
    pub fn new_isolated(width: u32, height: u32, initial_url_arg: Option<&str>) -> Self {
        Self::with_profile(width, height, initial_url_arg, BrowserStorage::in_memory(), HttpClient::new(), false)
    }

    /// Ephemeral private/incognito session: zero disk reads/writes across cookies,
    /// HTTP cache, localStorage, IndexedDB, OPFS, history, bookmarks, downloads,
    /// sessions, and spellcheck user dictionary.
    pub fn new_incognito(width: u32, height: u32, initial_url_arg: Option<&str>) -> Self {
        Self::with_profile(width, height, initial_url_arg, BrowserStorage::incognito(), HttpClient::new(), false)
    }

    pub fn new_incognito_desktop(width: u32, height: u32, initial_url_arg: Option<&str>) -> Self {
        Self::with_profile(width, height, initial_url_arg, BrowserStorage::incognito(), HttpClient::new(), true)
    }

    pub fn new_profile_desktop(
        width: u32,
        height: u32,
        profile_name: &str,
        initial_url_arg: Option<&str>,
    ) -> Self {
        let mut mgr = crate::profile::ProfileManager::default();
        let info = mgr
            .ensure_profile(profile_name)
            .unwrap_or_else(|_| mgr.list()[0].clone());
        let dir = mgr.profile_dir(&info.id);
        let storage = BrowserStorage::load_for_profile(info.id, dir.clone());
        let http = HttpClient::with_persistent_profile(&dir);
        let mut app = Self::with_profile(width, height, initial_url_arg, storage, http, true);
        app.profile_manager = mgr;
        if initial_url_arg.is_none() {
            app.restore_session();
        }
        app
    }

    /// Desktop windows drive only the browser UI on their message loop.
    /// Every top-level tab owns a separate page thread.
    pub fn new_desktop(width: u32, height: u32, initial: Option<&str>) -> Self {
        let mgr = crate::profile::ProfileManager::default();
        let pid = crate::profile::ProfileId::default_profile();
        let pdir = mgr.profile_dir(&pid);
        let profile = BrowserStorage::load_for_profile(pid, pdir.clone());
        let http = HttpClient::with_persistent_profile(&pdir);
        let mut app = Self::with_profile(width, height, initial, profile, http, true);
        app.profile_manager = mgr;
        if initial.is_none() {
            app.restore_session();
        }
        app
    }

    pub fn new_isolated_desktop(width:u32,height:u32,initial:Option<&str>)->Self {
        Self::with_profile(width,height,initial,BrowserStorage::in_memory(),HttpClient::new(),true)
    }

    fn with_profile(
        width: u32, height: u32, initial_url_arg: Option<&str>,
        mut storage: BrowserStorage, http: HttpClient, threaded: bool,
    ) -> Self {
        http.set_accept_language(storage.settings.language.accept_language_header());
        http.set_dark_mode(storage.settings.dark_mode);
        let mut fonts = FontSystem::new();
        let painter = Painter::new(width, height);

        let first_url = initial_url_arg
            .filter(|s| !s.trim().is_empty())
            .map(|s| Url::from_user_input(s, &storage.settings.search_template))
            .unwrap_or_else(|| storage.settings.home());

        let ui_wake: Arc<OnceLock<WindowWaker>> = Arc::default();
        let vp_w = (width as f32 - crate::ui::scrollbar_gutter(&first_url)).max(200.0);
        let vp_h = (height as f32 - crate::ui::top_height(storage.settings.show_bookmark_bar)).max(200.0);
        let effective_reduced_motion = storage.settings.effective_reduced_motion();
        let first_tab = if threaded {
            Tab::desktop(
                1,
                first_url,
                http.clone(),
                &mut storage,
                vp_w,
                vp_h,
                true,
                Arc::clone(&ui_wake),
            )
        } else {
            Tab::new(1, first_url, http.clone(), &mut storage, vp_w, vp_h)
        };

        let mut omnibox = TextInput::default();
        omnibox.set_text(&first_tab.url.to_string());

        let chrome_layout = ChromeLayout::compute(
            width as f32,
            height as f32,
            1,
            0,
            &storage.bookmarks,
            storage.settings.show_bookmark_bar,
            &[],
            false,
            false,
            false,
            None,
            &mut fonts,
        ).for_page(&first_tab);

        let profile_manager = if storage.is_persistent() {
            crate::profile::ProfileManager::default()
        } else {
            crate::profile::ProfileManager::in_memory()
        };
        let mut app = Self {
            threaded,
            ui_wake,
            retiring: Vec::new(),
            tabs: vec![first_tab],
            active_tab: 0,
            closed_tabs: Vec::new(),
            next_tab_id: 2,
            next_rebound_popup_id: REBOUND_POPUP_ID_BASE,
            fullscreen: None,
            window_focused: true,
            window_visible: true,
            storage,
            profile_manager,
            download_manager: crate::downloads::DownloadManager::new(),
            tab_groups: Vec::new(),
            next_group_id: 1,
            http,
            fonts,
            painter,
            chrome_layout,
            omnibox,
            find_input: TextInput::default(),
            repl_input: TextInput::default(),
            focus: ActiveFocus::Page,
            suggestions: Vec::new(),
            selected_suggestion: None,
            show_find: false,
            show_devtools: false,
            show_site_info: false,
            panel: None,
            cleanup: None,
            context_menu: None,
            pending_page_menu: None,
            page_menu_serial: 0,
            native_button: None,
            page_pressed_buttons: 0,
            menu_keys: Vec::new(),
            settings_saved: true,
            devtools_tab: DevToolsTab::Elements,
            devtools_console: crate::ui::console::DevToolsConsoleStore::default(),
            devtools_network: crate::ui::network::DevToolsNetworkStore::default(),
            perf_state: crate::ui::perf::AppPerfState::default(),
            devtools_sources: crate::ui::sources::DevToolsSourcesStore::default(),
            devtools_app: crate::ui::application::DevToolsAppStore::default(),
            devtools_a11y: crate::ui::a11y_panel::DevToolsA11yStore::default(),
            remote_debug: None,
            pending_password_prompt: None,
            autofill_suggestion: None,
            mouse_pos: (-1000.0, -1000.0),
            dragging_scrollbar: None,
            dragging_console_scrollbar: None,
            dragging_omnibox: false,
            dragging_repl: false,
            should_quit: false,
            needs_redraw: true,
            gpu_video_overlay: false,
            top_chrome_dirty: true,
            last_present_sig: None,
            last_present_scrollbar: (0, None, false),
            last_present_hovered_link: None,
            presented_vp_state: None,
            vp_underlays: Vec::new(),
            os_wheel_enabled: threaded,
            wheel_speed: WheelSpeedModel::default(),
            start_time: Instant::now(),
            last_loading_redraw: Instant::now(),
            last_telemetry_redraw: Instant::now(),
            caret_epoch: Instant::now(),
            last_caret_on: true,
            last_focused_node: None,
            last_effective_reduced_motion: effective_reduced_motion,
            last_reduced_motion_check: Some(Instant::now()),
            last_cache_focus: None,
        };
        app.sync_cache_active_tab();
        app
    }

    /// Attaches the native window's cross-thread event-loop waker so tab workers
    /// wake `wait_events_timeout` immediately when a new frame or update commits.
    pub fn attach_waker(&self, waker: WindowWaker) {
        let _ = self.ui_wake.set(waker);
    }

    pub fn set_os_wheel_enabled(&mut self, enabled: bool) {
        self.os_wheel_enabled = enabled;
    }

    pub fn set_wheel_scroll_setting_override(&mut self, setting: Option<WheelScrollSetting>) {
        self.wheel_speed.set_override(setting);
    }

    /// Enables or disables Direct3D 11 hardware NV12 video overlay promotion across tabs.
    pub fn set_gpu_video_overlay(&mut self, enabled: bool) {
        if self.gpu_video_overlay != enabled {
            self.gpu_video_overlay = enabled;
            for tab in &mut self.tabs {
                tab.configure_gpu_video(enabled);
            }
            self.top_chrome_dirty = true;
            self.needs_redraw = true;
        }
    }

    /// True when the active tab has a fresh GPU NV12 video frame ready and no full
    /// UI redraw is pending, allowing the <1 ms video-only D3D11 present path.
    pub fn has_pending_video_only(&self) -> bool {
        self.window_visible
            && !self.should_quit
            && self.gpu_video_overlay
            && self.cur_tab().has_video_overlay_dirty()
    }

    /// Fast-path GPU video-only present: skips chrome repaint and UI texture upload,
    /// updating only the D3D11 NV12 Y/UV textures over the already-resident UI texture.
    pub fn present_video_only(&mut self, window: &mut PlatformWindow) {
        if !self.window_visible || self.should_quit {
            let _ = self.tabs[self.active_tab].take_video_overlay_dirty();
            return;
        }
        let _ = self.tabs[self.active_tab].take_video_overlay_dirty();
        let (win_w, win_h) = window.size();
        let nav_flags = u8::from(self.tabs[self.active_tab].can_go_back())
            | (u8::from(self.tabs[self.active_tab].can_go_forward()) << 1);
        let cur_sig = (
            win_w,
            win_h,
            self.tabs[self.active_tab].id,
            self.tabs[self.active_tab].nav_generation,
            self.tabs[self.active_tab].zoom.to_bits(),
            self.tabs.len(),
            nav_flags,
        );
        if self.last_present_sig == Some(cur_sig) && (win_w, win_h) == (self.painter.width, self.painter.height) {
            let vp = self.chrome_layout.webpage_viewport;
            let present_t0 = Instant::now();
            if let Some(overlay) = self.tabs[self.active_tab].active_video_overlay(vp)
                && window.present_video_only(overlay)
            {
                let present_us = present_t0.elapsed().as_micros().min(u32::MAX as u128) as u32;
                self.tabs[self.active_tab].note_video_submission(window.submitted_video());
                let tab_id = self.tabs[self.active_tab].id;
                let stages = self.tabs[self.active_tab].latest_stage_timings();
                self.perf_state.record_frame(
                    Instant::now(),
                    tab_id,
                    stages,
                    0,
                    present_us,
                    crate::ui::perf::PresentMode::VideoOnly,
                );
                return;
            }
        }
        // Fallback to a full UI+video present (e.g. first frame, resize, or device-lost recovery).
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
        self.render_and_present(window);
    }

    fn caret_is_visible(&self) -> bool {
        (self.caret_epoch.elapsed().as_millis() / 530) % 2 == 0
    }

    fn reset_caret_blink(&mut self) {
        self.caret_epoch = Instant::now();
        self.last_caret_on = true;
    }

    pub fn cur_tab(&self) -> &Tab {
        &self.tabs[self.active_tab]
    }

    pub fn cur_tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active_tab]
    }

    pub fn window_title(&self) -> String {
        let tab = self.cur_tab();
        let title = if tab.url.scheme == "about" {
            tab.title.strip_suffix(" — Ferrum").unwrap_or(&tab.title)
        } else {
            &tab.title
        };
        let title = crate::storage::links::text(title, 240);
        if title.ends_with(" — Ferrum Browser") || title == "Ferrum Browser" {
            title.to_owned()
        } else {
            format!("{title} — Ferrum Browser")
        }
    }

    pub fn has_active_animations_or_loading(&self) -> bool {
        self.tabs.iter().any(|t| t.is_loading() || t.worker_active())
            || self.cur_tab().has_active_image_animations()
            || self.cur_tab().has_progress_animation()
            || self
                .cur_tab()
                .js
                .as_ref()
                .map(|j| j.has_active_animations())
                .unwrap_or(false)
    }

    /// Wait only for the remainder of a frame. Input, renderer commits and
    /// video still wake the window immediately through its native message queue.
    pub fn next_event_wait(&self) -> Duration {
        let now = Instant::now();
        let cap = if crate::ui::has_active_ui_animation() || self.has_console_edge_autoscroll() {
            ferrum_platform::frame_interval()
        } else {
            Duration::from_millis(100)
        };
        self.tabs.iter().filter_map(|tab| tab.time_until_tick(now)).fold(cap, Duration::min)
    }

    fn sync_cache_active_tab(&mut self) {
        let tab = &self.tabs[self.active_tab];
        let tab_id = tab.id;
        let nav_gen = tab.nav_generation;
        if let Some((prev_id, prev_gen, prev_host)) = &self.last_cache_focus
            && *prev_id == tab_id
            && *prev_gen == nav_gen
            && *prev_host == tab.url.host
        {
            return;
        }
        let url = tab.url.clone();
        self.last_cache_focus = Some((tab_id, nav_gen, url.host.clone()));
        self.http.cache.set_active_tab(tab_id, Some(&url));
    }

    pub fn sync_omnibox_from_active_tab(&mut self) {
        if self.focus != ActiveFocus::Omnibox {
            let u = self.cur_tab().url.to_string();
            self.omnibox.set_text(&u);
        }
        self.sync_cache_active_tab();
    }

    fn refresh_after_tab_switch(&mut self) {
        self.page_pressed_buttons = 0;
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            if i != self.active_tab {
                tab.cancel_pointer_drag();
            }
        }
        self.focus = ActiveFocus::Page;
        self.cancel_console_drags();
        self.perf_state.on_tab_switched();
        self.suggestions.clear();
        self.selected_suggestion = None;
        self.show_site_info = false;
        self.context_menu = None;
        self.pending_page_menu = None;
        self.sync_omnibox_from_active_tab();
        if self.show_find {
            let query = self.find_input.text.clone();
            self.cur_tab_mut().update_find_query(&query);
        }
        self.notify_active_devtools_panel();
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
    }

    fn open_home_tab(&mut self) {
        let home = self.storage.settings.home();
        self.open_new_tab(home, true);
        self.focus = ActiveFocus::Omnibox;
        self.omnibox.select_all();
        self.reset_caret_blink();
    }

    pub fn open_new_tab(&mut self, url: Url, switch_to: bool) {
        self.open_new_tab_request(ferrum_js::OpenTabRequest::bare(url), switch_to, None);
    }

    fn browsing_group_id_for(&self, tab_id: u32) -> u64 {
        self.tabs
            .iter()
            .find(|t| t.id == tab_id)
            .map_or(tab_id as u64, |t| t.browsing_group_id)
    }

    fn blank_creator_for_navigation(
        target_url: &Url,
        target_sandbox: Option<ferrum_js::PopupSandbox>,
        initiator_url: Option<&Url>,
        explicit_base_url: Option<&Url>,
        explicit_origin: Option<&str>,
    ) -> Option<crate::tab::BlankCreator> {
        if target_url.scheme != "about"
            || target_url.opaque.as_deref() != Some("blank")
            || target_sandbox.is_some_and(|sb| !sb.allow_same_origin)
        {
            return None;
        }
        let origin = explicit_origin
            .filter(|o| !o.is_empty() && *o != "null")
            .map(str::to_owned)
            .or_else(|| {
                initiator_url
                    .filter(|u| matches!(u.scheme.as_str(), "http" | "https"))
                    .map(Url::web_origin)
            });
        let base_url = explicit_base_url
            .filter(|u| matches!(u.scheme.as_str(), "http" | "https"))
            .cloned()
            .or_else(|| {
                initiator_url
                    .filter(|u| matches!(u.scheme.as_str(), "http" | "https"))
                    .cloned()
            });
        (origin.is_some() || base_url.is_some())
            .then_some(crate::tab::BlankCreator { base_url, origin })
    }

    fn prune_obsolete_popup_aliases(&mut self, tab_idx: usize) {
        let live_gens: Vec<(u32, u64)> = self
            .tabs
            .iter()
            .map(|t| (t.id, t.nav_generation))
            .collect();
        let tab = &mut self.tabs[tab_idx];
        tab.popup_aliases
            .retain(|&(oid, ogen, _)| live_gens.contains(&(oid, ogen)));
        let live_aliases = &tab.popup_aliases;
        tab.popup_alias_origins
            .retain(|key, _| live_aliases.contains(key));
    }

    pub fn open_new_tab_request(
        &mut self,
        request: ferrum_js::OpenTabRequest,
        switch_to: bool,
        opener: Option<(u32, u64)>,
    ) {
        if let Some(ref target_name) = request.window_name
            && !target_name.is_empty()
            && let Some(opener_key) = opener
        {
            let opener_group = self.browsing_group_id_for(opener_key.0);
            if let Some(idx) = self.tabs.iter().position(|t| {
                t.id != opener_key.0
                    && t.current_window_name().as_deref() == Some(target_name.as_str())
                    && t.popup_sandbox == request.sandbox
                    && t.browsing_group_id == opener_group
            }) {
                if let Some(pid) = request.popup_id {
                    let key = (opener_key.0, opener_key.1, pid);
                    self.prune_obsolete_popup_aliases(idx);
                    if !self.tabs[idx].matches_popup_key(key) {
                        if self.tabs[idx].popup_aliases.len() < 32 {
                            let alias_origin = if request
                                .sandbox
                                .is_none_or(|sb| sb.allow_same_origin)
                            {
                                request
                                    .creator_origin
                                    .clone()
                                    .filter(|o| !o.is_empty() && o != "null")
                            } else {
                                None
                            };
                            self.tabs[idx].popup_aliases.push(key);
                            if let Some(ref ao) = alias_origin {
                                self.tabs[idx].popup_alias_origins.insert(key, ao.clone());
                            }
                            let target_closable = self.tabs[idx].is_script_closable();
                            let committed = self.tabs[idx].committed_popup_location();
                            if let Some(caller) = self.tabs.iter_mut().find(|t| {
                                t.id == opener_key.0 && t.nav_generation == opener_key.1
                            }) {
                                if !target_closable {
                                    caller.notify_popup_closable(opener_key.1, pid, false);
                                }
                                if let Some((target_url, target_origin)) = committed {
                                    let same = target_origin != "null"
                                        && alias_origin.as_deref() == Some(target_origin.as_str());
                                    if same {
                                        caller.notify_popup_navigated(
                                            opener_key.1,
                                            pid,
                                            &target_url,
                                            &target_origin,
                                        );
                                    } else {
                                        caller.notify_popup_navigated(
                                            opener_key.1,
                                            pid,
                                            "",
                                            "null",
                                        );
                                    }
                                }
                            }
                        } else if let Some(caller) = self
                            .tabs
                            .iter_mut()
                            .find(|t| t.id == opener_key.0 && t.nav_generation == opener_key.1)
                        {
                            caller.notify_popup_closed(opener_key.1, pid);
                        }
                    }
                }
                if request.navigate_if_reused {
                    let req_creator_base = request.creator_base_url.clone();
                    let req_creator_origin = request.creator_origin.clone();
                    let http_req = request.into_http_request();
                    let blank_creator = Self::blank_creator_for_navigation(
                        &http_req.url,
                        self.tabs[idx].popup_sandbox,
                        http_req.initiator_url.as_ref(),
                        req_creator_base.as_ref(),
                        req_creator_origin.as_deref(),
                    );
                    self.tabs[idx].last_reported_popup_location = None;
                    self.tabs[idx].send_request_with_blank_creator(
                        http_req,
                        true,
                        blank_creator,
                        &mut self.storage,
                    );
                }
                if switch_to {
                    self.active_tab = idx;
                    self.refresh_after_tab_switch();
                }
                self.top_chrome_dirty = true;
                self.needs_redraw = true;
                return;
            }
        }
        if !request.allow_create {
            if let (Some((oid, ogen)), Some(pid)) = (opener, request.popup_id)
                && let Some(caller) = self
                    .tabs
                    .iter_mut()
                    .find(|t| t.id == oid && t.nav_generation == ogen)
            {
                caller.notify_popup_closed(ogen, pid);
            }
            return;
        }
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let popup_id = request.popup_id;
        let window_name = request.window_name.clone();
        let sandbox = request.sandbox;
        let req_creator_base = request.creator_base_url.clone();
        let req_creator_origin = request.creator_origin.clone();
        let req_session_snapshot = request.session_storage_snapshot.clone();
        let http_req = request.into_http_request();
        let vp = self.chrome_layout.webpage_viewport;
        let width = vp.width + crate::ui::scrollbar_gutter(&self.cur_tab().url)
            - crate::ui::scrollbar_gutter(&http_req.url);
        let tab_opener = opener
            .zip(popup_id)
            .map(|((opener_tab_id, opener_nav_gen), pid)| (opener_tab_id, opener_nav_gen, pid));
        let has_named_link = tab_opener.is_some() || window_name.is_some();
        let initial_blank = if tab_opener.is_some() {
            Self::blank_creator_for_navigation(
                &http_req.url,
                sandbox,
                http_req.initiator_url.as_ref(),
                req_creator_base.as_ref(),
                req_creator_origin.as_deref(),
            )
        } else {
            None
        };
        let (creator_base_url, creator_origin) = match initial_blank {
            Some(bc) => (bc.base_url, bc.origin),
            None => (None, None),
        };
        let opener_origin = if tab_opener.is_some() && sandbox.is_none_or(|sb| sb.allow_same_origin) {
            req_creator_origin
                .clone()
                .filter(|o| !o.is_empty() && o != "null")
        } else {
            None
        };
        let cloned_session = if tab_opener.is_some()
            && sandbox.is_none_or(|sb| sb.allow_same_origin)
        {
            let session = opener
                .and_then(|(oid, _)| {
                    self.tabs
                        .iter()
                        .find(|t| t.id == oid)
                        .map(Tab::snapshot_session_storage)
                })
                .unwrap_or_default();
            if let Some((snap_origin, snap_entries)) = req_session_snapshot {
                session.replace_encoded_entries(&snap_origin, snap_entries);
            }
            Some(session)
        } else {
            None
        };
        let popup_init = crate::tab::TabPopupInit {
            opener: tab_opener,
            window_name,
            sandbox,
            host_named_windows: Vec::new(),
            creator_base_url,
            creator_origin,
        };
        let mut client = self.http.clone();
        if sandbox.is_some_and(|sb| !sb.allow_same_origin) {
            client.cookies = ferrum_net::CookieJar::new();
            client.cache = ferrum_net::HttpCache::new();
        }
        let mut tab = if self.threaded {
            Tab::desktop_with_request(
                id,
                http_req,
                client,
                &mut self.storage,
                width,
                vp.height,
                switch_to,
                Arc::clone(&self.ui_wake),
                popup_init,
                cloned_session,
            )
        } else {
            Tab::new_with_request(
                id,
                http_req,
                client,
                &mut self.storage,
                width,
                vp.height,
                popup_init,
                cloned_session,
            )
        };
        tab.opener_origin = opener_origin;
        tab.opened_by_script = tab_opener.is_some();
        if has_named_link {
            tab.named_opener = opener;
            if let Some((oid, _)) = opener {
                tab.browsing_group_id = self.browsing_group_id_for(oid);
            }
        }
        tab.configure_gpu_video(self.gpu_video_overlay);
        self.tabs.push(tab);
        self.sync_popup_window_names();
        if switch_to {
            self.active_tab = self.tabs.len() - 1;
            self.refresh_after_tab_switch();
        }
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
    }

    pub(crate) fn sync_popup_window_names(&mut self) {
        let mut notifications: Vec<(u32, u64, u64, String)> = Vec::new();
        let mut loc_notifications: Vec<(u32, u64, u64, String, String, Option<String>)> =
            Vec::new();
        let mut closable_notifications: Vec<(u32, u64, u64, bool)> = Vec::new();
        for tab in &mut self.tabs {
            let cur_name = tab.current_window_name();
            if cur_name != tab.last_reported_window_name {
                tab.last_reported_window_name = cur_name.clone();
                let new_name = cur_name.unwrap_or_default();
                for (oid, ogen, pid) in
                    tab.opener.into_iter().chain(tab.popup_aliases.iter().copied())
                {
                    notifications.push((oid, ogen, pid, new_name.clone()));
                }
            }
            let cur_closable = Some(tab.is_script_closable());
            if cur_closable != tab.last_reported_script_closable {
                tab.last_reported_script_closable = cur_closable;
                let closable = cur_closable.unwrap_or(true);
                for (oid, ogen, pid) in
                    tab.opener.into_iter().chain(tab.popup_aliases.iter().copied())
                {
                    closable_notifications.push((oid, ogen, pid, closable));
                }
            }
            let cur_loc = tab.committed_popup_location();
            if let Some((ref url_str, ref origin_str)) = cur_loc
                && cur_loc != tab.last_reported_popup_location
            {
                tab.last_reported_popup_location = cur_loc.clone();
                let primary = tab.opener;
                let opener_orig = tab.opener_origin.clone();
                for key @ (oid, ogen, pid) in
                    tab.opener.into_iter().chain(tab.popup_aliases.iter().copied())
                {
                    let handle_origin = if primary == Some(key) {
                        opener_orig.clone()
                    } else {
                        tab.popup_alias_origins.get(&key).cloned()
                    };
                    loc_notifications.push((
                        oid,
                        ogen,
                        pid,
                        url_str.clone(),
                        origin_str.clone(),
                        handle_origin,
                    ));
                }
            }
        }
        for (oid, ogen, pid, new_name) in notifications {
            if let Some(opener) = self
                .tabs
                .iter_mut()
                .find(|t| t.id == oid && t.nav_generation == ogen)
            {
                opener.notify_popup_renamed(ogen, pid, &new_name);
            }
        }
        for (oid, ogen, pid, closable) in closable_notifications {
            if let Some(opener) = self
                .tabs
                .iter_mut()
                .find(|t| t.id == oid && t.nav_generation == ogen)
            {
                opener.notify_popup_closable(ogen, pid, closable);
            }
        }
        for (oid, ogen, pid, url_str, origin_str, handle_origin) in loc_notifications {
            if let Some(opener) = self
                .tabs
                .iter_mut()
                .find(|t| t.id == oid && t.nav_generation == ogen)
            {
                let same_origin = origin_str != "null"
                    && handle_origin.as_deref() == Some(origin_str.as_str());
                if same_origin {
                    opener.notify_popup_navigated(ogen, pid, &url_str, &origin_str);
                } else {
                    opener.notify_popup_navigated(ogen, pid, "", "null");
                }
            }
        }
        let snapshot: Vec<(u32, u64, Option<ferrum_js::PopupSandbox>, Option<String>, bool)> = self
            .tabs
            .iter()
            .map(|t| {
                (
                    t.id,
                    t.browsing_group_id,
                    t.popup_sandbox,
                    t.current_window_name(),
                    t.is_script_closable(),
                )
            })
            .collect();
        for (idx, (tab_id, group_id, sandbox, _, _)) in snapshot.iter().enumerate() {
            let mut reachable: Vec<(String, bool)> = Vec::new();
            for (other_id, other_group, other_sb, other_name, other_closable) in &snapshot {
                if *other_id != *tab_id
                    && *other_group == *group_id
                    && *other_sb == *sandbox
                    && let Some(name) = other_name.as_ref().filter(|n| !n.is_empty())
                    && !reachable.iter().any(|(existing, _)| existing == name)
                {
                    reachable.push((name.clone(), *other_closable));
                }
            }
            reachable.sort_by(|a, b| a.0.cmp(&b.0));
            let tab_gen = self.tabs[idx].nav_generation;
            if reachable != self.tabs[idx].last_synced_host_names
                || tab_gen != self.tabs[idx].last_synced_host_gen
            {
                self.tabs[idx].last_synced_host_names = reachable.clone();
                self.tabs[idx].last_synced_host_gen = tab_gen;
                self.tabs[idx].notify_host_named_windows(reachable);
            }
        }
    }

    fn apply_popup_batch(
        &mut self,
        new_tabs: Vec<((u32, u64), ferrum_js::OpenTabRequest, bool)>,
        popup_ops: Vec<((u32, u64), u64, ferrum_js::PopupOp)>,
    ) {
        enum BatchAction {
            Open((u32, u64), ferrum_js::OpenTabRequest, bool),
            Op((u32, u64), ferrum_js::PopupOp),
        }
        let mut tab_order: Vec<u32> = Vec::new();
        let mut entries: Vec<(usize, u64, usize, BatchAction)> =
            Vec::with_capacity(new_tabs.len() + popup_ops.len());
        let mut order_idx = 0usize;
        for (opener_key, req, active) in new_tabs {
            let tab_pos = match tab_order.iter().position(|&id| id == opener_key.0) {
                Some(p) => p,
                None => {
                    tab_order.push(opener_key.0);
                    tab_order.len() - 1
                }
            };
            let seq = req.seq;
            entries.push((tab_pos, seq, order_idx, BatchAction::Open(opener_key, req, active)));
            order_idx += 1;
        }
        for (opener_key, seq, op) in popup_ops {
            let tab_pos = match tab_order.iter().position(|&id| id == opener_key.0) {
                Some(p) => p,
                None => {
                    tab_order.push(opener_key.0);
                    tab_order.len() - 1
                }
            };
            entries.push((tab_pos, seq, order_idx, BatchAction::Op(opener_key, op)));
            order_idx += 1;
        }
        entries.sort_by_key(|(tab_pos, seq, idx, _)| (*tab_pos, *seq, *idx));
        for (_, _, _, action) in entries {
            match action {
                BatchAction::Open(opener_key, req, active) => {
                    self.open_new_tab_request(req, active, Some(opener_key));
                }
                BatchAction::Op((opener_id, opener_nav_gen), op) => {
                    self.apply_popup_op(opener_id, opener_nav_gen, op);
                }
            }
        }
    }

    pub(crate) fn apply_popup_op(
        &mut self,
        opener_tab_id: u32,
        opener_nav_gen: u64,
        op: ferrum_js::PopupOp,
    ) {
        match op {
            ferrum_js::PopupOp::Navigate(
                popup_id,
                url,
                replace,
                initiator_url,
                referrer_policy,
                creator_base_url,
                creator_origin,
            ) => {
                if let Some(tab) = self
                    .tabs
                    .iter_mut()
                    .find(|t| t.matches_popup_key((opener_tab_id, opener_nav_gen, popup_id)))
                {
                    let blank_creator = Self::blank_creator_for_navigation(
                        &url,
                        tab.popup_sandbox,
                        initiator_url.as_ref(),
                        creator_base_url.as_ref(),
                        creator_origin.as_deref(),
                    );
                    let mut req = ferrum_net::HttpRequest::get(url);
                    req.initiator_url = initiator_url;
                    req.referrer_policy = referrer_policy;
                    tab.last_reported_popup_location = None;
                    tab.send_request_with_blank_creator(
                        req,
                        !replace,
                        blank_creator,
                        &mut self.storage,
                    );
                    self.top_chrome_dirty = true;
                    self.needs_redraw = true;
                }
            }
            ferrum_js::PopupOp::Close(popup_id) => {
                if let Some(idx) = self
                    .tabs
                    .iter()
                    .position(|t| t.matches_popup_key((opener_tab_id, opener_nav_gen, popup_id)))
                {
                    if self.tabs[idx].is_script_closable() {
                        self.close_tab(idx);
                    } else if let Some(caller) = self
                        .tabs
                        .iter_mut()
                        .find(|t| t.id == opener_tab_id && t.nav_generation == opener_nav_gen)
                    {
                        caller.notify_popup_closable(opener_nav_gen, popup_id, false);
                    }
                }
            }
            ferrum_js::PopupOp::Focus(popup_id) => {
                if let Some(idx) = self
                    .tabs
                    .iter()
                    .position(|t| t.matches_popup_key((opener_tab_id, opener_nav_gen, popup_id)))
                {
                    self.active_tab = idx;
                    self.refresh_after_tab_switch();
                    self.top_chrome_dirty = true;
                    self.needs_redraw = true;
                }
            }
            ferrum_js::PopupOp::PostMessage(
                popup_id,
                sender_realm,
                payload,
                source_origin,
                target_origin,
            ) => {
                if let Some(tab) = self
                    .tabs
                    .iter_mut()
                    .find(|t| t.matches_popup_key((opener_tab_id, opener_nav_gen, popup_id)))
                {
                    tab.deliver_popup_message(
                        ferrum_js::PopupSource::Opener(
                            opener_tab_id,
                            opener_nav_gen,
                            popup_id,
                            sender_realm,
                        ),
                        payload,
                        source_origin,
                        target_origin,
                    );
                }
            }
            ferrum_js::PopupOp::ReplyMessage(
                target_tab_id,
                target_nav_gen,
                popup_id,
                reply_realm,
                payload,
                source_origin,
                target_origin,
            ) => {
                let key = (target_tab_id, target_nav_gen, popup_id);
                let is_primary_opener = self
                    .tabs
                    .iter()
                    .any(|t| t.id == opener_tab_id && t.opener == Some(key));
                let is_alias = !is_primary_opener
                    && self
                        .tabs
                        .iter()
                        .any(|t| t.id == opener_tab_id && t.popup_aliases.contains(&key));
                if is_primary_opener {
                    if let Some(target_idx) = self.tabs.iter().position(|t| t.id == target_tab_id) {
                        let target_gen = self.tabs[target_idx].nav_generation;
                        let source = if target_gen == target_nav_gen {
                            ferrum_js::PopupSource::Popup(popup_id, reply_realm)
                        } else {
                            let existing_rebound = self
                                .tabs
                                .iter()
                                .find(|t| t.id == opener_tab_id)
                                .and_then(|sender_tab| {
                                    sender_tab.popup_aliases.iter().find_map(|&(tid, tgen, pid)| {
                                        (tid == target_tab_id
                                            && tgen == target_gen
                                            && pid >= REBOUND_POPUP_ID_BASE)
                                            .then_some(pid)
                                    })
                                });
                            let rebound_id = match existing_rebound {
                                Some(id) => Some(id),
                                None => {
                                    let id = self.next_rebound_popup_id;
                                    self.next_rebound_popup_id =
                                        self.next_rebound_popup_id.wrapping_add(1).max(REBOUND_POPUP_ID_BASE);
                                    if let Some(sender_idx) =
                                        self.tabs.iter().position(|t| t.id == opener_tab_id)
                                    {
                                        let target_eff_origin = self.tabs[target_idx].effective_origin();
                                        self.prune_obsolete_popup_aliases(sender_idx);
                                        let sender_tab = &mut self.tabs[sender_idx];
                                        sender_tab.popup_aliases.retain(|&(tid, _, pid)| {
                                            !(tid == target_tab_id && pid >= REBOUND_POPUP_ID_BASE)
                                        });
                                        let live_aliases = &sender_tab.popup_aliases;
                                        sender_tab
                                            .popup_alias_origins
                                            .retain(|k, _| live_aliases.contains(k));
                                        let rebound = (target_tab_id, target_gen, id);
                                        if sender_tab.matches_popup_key(rebound) {
                                            Some(id)
                                        } else if sender_tab.popup_aliases.len() < 32 {
                                            sender_tab.popup_aliases.push(rebound);
                                            if target_eff_origin != "null" {
                                                sender_tab
                                                    .popup_alias_origins
                                                    .insert(rebound, target_eff_origin);
                                            }
                                            Some(id)
                                        } else {
                                            None
                                        }
                                    } else {
                                        None
                                    }
                                }
                            };
                            let Some(rebound_id) = rebound_id else {
                                return;
                            };
                            ferrum_js::PopupSource::ReboundPopup(rebound_id)
                        };
                        let (delivery_pid, delivery_gen, handle_origin) = match source {
                            ferrum_js::PopupSource::ReboundPopup(rebound_id) => {
                                let eff = self.tabs[target_idx].effective_origin();
                                (rebound_id, target_gen, (eff != "null").then_some(eff))
                            }
                            ferrum_js::PopupSource::Popup(pid, _) => {
                                let orig = self
                                    .tabs
                                    .iter()
                                    .find(|t| t.id == opener_tab_id)
                                    .and_then(|t| t.opener_origin.clone());
                                (pid, target_gen, orig)
                            }
                            ferrum_js::PopupSource::Opener(..) => (popup_id, target_gen, None),
                        };
                        let sender_meta = self.tabs.iter().find(|t| t.id == opener_tab_id).map(|t| {
                            (t.is_script_closable(), t.committed_popup_location())
                        });
                        if let Some((sender_closable, sender_loc)) = sender_meta {
                            if !sender_closable {
                                self.tabs[target_idx].notify_popup_closable(
                                    delivery_gen,
                                    delivery_pid,
                                    false,
                                );
                            }
                            if let Some((sender_url, sender_origin)) = sender_loc {
                                let same = sender_origin != "null"
                                    && handle_origin.as_deref() == Some(sender_origin.as_str());
                                if same {
                                    self.tabs[target_idx].notify_popup_navigated(
                                        delivery_gen,
                                        delivery_pid,
                                        &sender_url,
                                        &sender_origin,
                                    );
                                } else {
                                    self.tabs[target_idx].notify_popup_navigated(
                                        delivery_gen,
                                        delivery_pid,
                                        "",
                                        "null",
                                    );
                                }
                            }
                        }
                        self.tabs[target_idx].deliver_popup_message(
                            source,
                            payload,
                            source_origin,
                            target_origin,
                        );
                    }
                } else if is_alias {
                    let sender_meta = self.tabs.iter().find(|t| t.id == opener_tab_id).map(|t| {
                        (
                            t.is_script_closable(),
                            t.committed_popup_location(),
                            t.popup_alias_origins.get(&key).cloned(),
                        )
                    });
                    if let Some(target_tab) = self
                        .tabs
                        .iter_mut()
                        .find(|t| t.id == target_tab_id && t.nav_generation == target_nav_gen)
                    {
                        if let Some((sender_closable, sender_loc, alias_origin)) = sender_meta {
                            if !sender_closable {
                                target_tab.notify_popup_closable(target_nav_gen, popup_id, false);
                            }
                            if let Some((sender_url, sender_origin)) = sender_loc {
                                let same = sender_origin != "null"
                                    && alias_origin.as_deref() == Some(sender_origin.as_str());
                                if same {
                                    target_tab.notify_popup_navigated(
                                        target_nav_gen,
                                        popup_id,
                                        &sender_url,
                                        &sender_origin,
                                    );
                                } else {
                                    target_tab.notify_popup_navigated(
                                        target_nav_gen,
                                        popup_id,
                                        "",
                                        "null",
                                    );
                                }
                            }
                        }
                        target_tab.deliver_popup_message(
                            ferrum_js::PopupSource::Popup(popup_id, reply_realm),
                            payload,
                            source_origin,
                            target_origin,
                        );
                    }
                }
            }
        }
    }

    // A tab disappears from the UI immediately. Keep ownership until its
    // broker has stopped and released the per-process sandbox profile.
    fn reap_renderers(&mut self) {
        let mut i = 0;
        while i < self.retiring.len() {
            if self.retiring[i].is_finished() {
                let _ = self.retiring.swap_remove(i).join();
            } else {
                i += 1;
            }
        }
    }

    pub fn shutdown(&mut self) {
        if self.should_quit {
            return;
        }
        for tab in &mut self.tabs {
            if let Some(handle) = tab.stop_renderer() {
                self.retiring.push(handle);
            }
        }
        let deadline = Instant::now() + std::time::Duration::from_millis(1200);
        while !self.retiring.is_empty() {
            self.reap_renderers();
            if self.retiring.is_empty() || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        self.finish_cleanup(true);
        self.flush_all_tabs_storage();
        let profile_scope = self.storage.resource_cache_scope();
        crate::resource_cache::clear_scope(profile_scope);
        // The host (L2) store holds processed artifact blobs of the same
        // scopes: clear the profile scope there too before releasing
        // ephemeral ranges of the closing tabs.
        crate::resource_cache_host::clear_scope(profile_scope);
        let mut scopes = Vec::new();
        let mut owners = Vec::new();
        for tab in &self.tabs {
            tab.collect_cache_scopes(&mut scopes);
            owners.push(tab.ephemeral_owner());
        }
        // Opaque popup/iframe tabs and their embedded frames own ephemeral scopes.
        crate::resource_cache::release_ephemeral_scopes(&scopes, &[profile_scope]);
        for owner in owners {
            crate::resource_cache_host::release_ephemeral_scopes(owner);
        }
        self.should_quit = true;
    }

    pub fn flush_all_tabs_storage(&mut self) {
        self.storage.merge_tab_updates();
        if !self.storage.incognito {
            self.http.cookies.save();
            self.save_session();
            self.storage.save_all();
        }
    }

    pub fn is_incognito(&self) -> bool {
        self.storage.incognito
    }

    /// Launches a separate isolated incognito browser window on desktop.
    /// Returns `false` if spawning the process fails.
    pub fn launch_incognito_window(&self) -> bool {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        std::process::Command::new(exe).arg("--incognito").spawn().is_ok()
    }

    /// Switches this browser session to another profile directory, flushing
    /// the outgoing profile's state and reloading isolated cookies, cache,
    /// storage, bookmarks, history, downloads, spellcheck dictionary, and tabs.
    pub fn switch_profile(&mut self, profile_id: &crate::profile::ProfileId) {
        self.flush_all_tabs_storage();
        let dir = self.profile_manager.profile_dir(profile_id);
        let new_storage = BrowserStorage::load_for_profile(profile_id.clone(), dir.clone());
        let new_http = HttpClient::with_persistent_profile(&dir);
        new_http.set_accept_language(new_storage.settings.language.accept_language_header());
        new_http.set_dark_mode(new_storage.settings.dark_mode);
        self.storage = new_storage;
        self.http = new_http;
        self.tab_groups.clear();
        self.closed_tabs.clear();
        let home = self.storage.settings.home();
        let vp = self.chrome_layout.webpage_viewport;
        let tab_id = self.next_tab_id;
        self.next_tab_id += 1;
        let mut first_tab = if self.threaded {
            Tab::desktop(
                tab_id,
                home,
                self.http.clone(),
                &mut self.storage,
                vp.width.max(200.0),
                vp.height.max(200.0),
                true,
                Arc::clone(&self.ui_wake),
            )
        } else {
            Tab::new(
                tab_id,
                home,
                self.http.clone(),
                &mut self.storage,
                vp.width.max(200.0),
                vp.height.max(200.0),
            )
        };
        first_tab.configure_gpu_video(self.gpu_video_overlay);
        let old_tabs = std::mem::replace(&mut self.tabs, vec![first_tab]);
        for mut tab in old_tabs {
            if let Some(handle) = tab.stop_renderer() {
                self.retiring.push(handle);
            }
        }
        self.active_tab = 0;
        let _ = self.restore_session();
        self.refresh_after_tab_switch();
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
    }

    /// Captures the current tab layout (URLs, pinned, muted, groups, active index).
    pub fn snapshot_session(&self) -> crate::tabs_meta::SessionSnapshot {
        crate::tabs_meta::SessionSnapshot {
            tabs: self
                .tabs
                .iter()
                .map(|t| crate::tabs_meta::SavedTab {
                    url: t.url.to_string(),
                    title: t.title.clone(),
                    pinned: t.pinned,
                    muted: t.muted,
                    group_id: t.group_id,
                })
                .collect(),
            active_index: self.active_tab,
            groups: self.tab_groups.clone(),
        }
    }

    pub fn save_session(&self) {
        if self.storage.is_persistent() {
            self.storage.save_session(&self.snapshot_session());
        }
    }

    pub fn restore_session(&mut self) -> bool {
        let snap = self.storage.load_session();
        if snap.tabs.is_empty() {
            return false;
        }
        let vp = self.chrome_layout.webpage_viewport;
        let mut restored = Vec::new();
        for saved in snap.tabs {
            if let Some(url) = crate::storage::links::native_destination(&saved.url) {
                let tab_id = self.next_tab_id;
                self.next_tab_id += 1;
                let mut tab = if self.threaded {
                    Tab::desktop(
                        tab_id,
                        url,
                        self.http.clone(),
                        &mut self.storage,
                        vp.width.max(200.0),
                        vp.height.max(200.0),
                        false,
                        Arc::clone(&self.ui_wake),
                    )
                } else {
                    Tab::new(
                        tab_id,
                        url,
                        self.http.clone(),
                        &mut self.storage,
                        vp.width.max(200.0),
                        vp.height.max(200.0),
                    )
                };
                tab.configure_gpu_video(self.gpu_video_overlay);
                tab.pinned = saved.pinned;
                tab.group_id = saved.group_id;
                if saved.muted {
                    tab.set_audio_muted(true);
                }
                if !saved.title.is_empty() {
                    tab.title = saved.title;
                }
                restored.push(tab);
            }
        }
        if restored.is_empty() {
            return false;
        }
        self.tab_groups = snap.groups;
        self.next_group_id = self
            .tab_groups
            .iter()
            .map(|g| g.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let old_tabs = std::mem::replace(&mut self.tabs, restored);
        for mut tab in old_tabs {
            if let Some(handle) = tab.stop_renderer() {
                self.retiring.push(handle);
            }
        }
        self.active_tab = snap.active_index.min(self.tabs.len() - 1);
        self.refresh_after_tab_switch();
        true
    }

    /// Pins or unpins a tab, keeping pinned tabs grouped on the left edge.
    pub fn pin_tab(&mut self, index: usize, pinned: bool) {
        if index >= self.tabs.len() || self.tabs[index].pinned == pinned {
            return;
        }
        self.tabs[index].pinned = pinned;
        let active_id = self.tabs[self.active_tab].id;
        let tab = self.tabs.remove(index);
        let insert_at = self.tabs.iter().take_while(|t| t.pinned).count();
        self.tabs.insert(insert_at, tab);
        self.active_tab = self
            .tabs
            .iter()
            .position(|t| t.id == active_id)
            .unwrap_or(0);
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
    }

    pub fn toggle_mute_tab(&mut self, index: usize) -> bool {
        let Some(tab) = self.tabs.get_mut(index) else {
            return false;
        };
        let next = !tab.muted;
        tab.set_audio_muted(next);
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
        next
    }

    pub fn duplicate_tab(&mut self, index: usize) -> Option<usize> {
        let url = self.tabs.get(index)?.url.clone();
        let group_id = self.tabs[index].group_id;
        self.open_new_tab(url, true);
        let new_idx = self.tabs.len() - 1;
        self.tabs[new_idx].group_id = group_id;
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
        Some(new_idx)
    }

    pub fn create_tab_group(
        &mut self,
        title: &str,
        color: crate::tabs_meta::TabGroupColor,
        tab_indices: &[usize],
    ) -> u64 {
        let id = self.next_group_id;
        self.next_group_id = self.next_group_id.saturating_add(1);
        self.tab_groups.push(crate::tabs_meta::TabGroup {
            id,
            title: if title.trim().is_empty() {
                format!("Group {id}")
            } else {
                title.trim().to_owned()
            },
            color,
            collapsed: false,
        });
        for &idx in tab_indices {
            if let Some(tab) = self.tabs.get_mut(idx) {
                tab.group_id = Some(id);
            }
        }
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
        id
    }

    pub fn toggle_group_collapsed(&mut self, group_id: u64) {
        if let Some(g) = self.tab_groups.iter_mut().find(|g| g.id == group_id) {
            g.collapsed = !g.collapsed;
            self.top_chrome_dirty = true;
            self.needs_redraw = true;
        }
    }

    pub fn remove_tab_from_group(&mut self, index: usize) {
        if let Some(tab) = self.tabs.get_mut(index) {
            if let Some(gid) = tab.group_id.take()
                && !self.tabs.iter().any(|t| t.group_id == Some(gid))
            {
                self.tab_groups.retain(|g| g.id != gid);
            }
            self.top_chrome_dirty = true;
            self.needs_redraw = true;
        }
    }

    pub fn start_download(&mut self, url: Url, raw_filename: &str) -> u64 {
        let dir = self.storage.downloads_dir();
        let persistent = self.storage.is_persistent();
        let id = self
            .download_manager
            .start(self.http.clone(), url, raw_filename, dir, persistent);
        self.sync_download_tasks();
        id
    }

    pub fn sync_download_tasks(&mut self) {
        let snap = self.download_manager.snapshot();
        if !snap.is_empty() {
            let mut changed = false;
            for task in snap {
                if task.state == crate::downloads::DownloadState::Completed
                    && !self
                        .storage
                        .downloads
                        .iter()
                        .any(|d| d.url == task.url && d.filename == task.filename)
                {
                    self.storage.downloads.push(crate::storage::DownloadItem {
                        filename: task.filename.clone(),
                        url: task.url.clone(),
                        size_bytes: task.received_bytes as usize,
                        saved_rel_path: task.saved_rel_path.clone(),
                    });
                    changed = true;
                }
                if let Some(existing) = self
                    .storage
                    .download_tasks
                    .iter_mut()
                    .find(|t| t.id == task.id)
                {
                    *existing = task;
                } else {
                    self.storage.download_tasks.push(task);
                }
            }
            if changed {
                self.storage.save_downloads();
            }
        }
    }

    pub fn close_tab(&mut self, index: usize) {
        if index >= self.tabs.len() { return; }
        let closing_active = index == self.active_tab;
        if let Some(tab) = self.tabs.get_mut(index) {
            self.storage.flush_local_storage();
            let closing_url = tab.url.clone();
            if closing_url.to_string() != "about:blank" {
                self.closed_tabs.push(closing_url);
                if self.closed_tabs.len() > 32 {
                    self.closed_tabs.remove(0);
                }
            }
        }
        if self.tabs.len() <= 1 {
            // Closing the last tab of the window: release its processed
            // resources instead of keeping them until process exit.
            let profile_scope = self.storage.resource_cache_scope();
            crate::resource_cache::clear_scope(profile_scope);
            crate::resource_cache_host::clear_scope(profile_scope);
            let mut last_scopes = Vec::new();
            self.tabs[0].collect_cache_scopes(&mut last_scopes);
            crate::resource_cache::release_ephemeral_scopes(&last_scopes, &[profile_scope]);
            // The tab keeps running (navigates home): release the host (L2)
            // artifacts of its ephemeral scopes but keep the tab's base range
            // mapped to its owner so later opaque contexts stay releasable.
            crate::resource_cache_host::release_retired_ephemeral_scopes(
                &last_scopes,
                &[profile_scope],
            );
            self.tabs[0].opener = None;
            self.tabs[0].popup_aliases.clear();
            self.tabs[0].popup_alias_origins.clear();
            self.tabs[0].named_opener = None;
            self.tabs[0].opened_by_script = false;
            self.tabs[0].last_reported_script_closable = None;
            self.tabs[0].browsing_group_id = self.tabs[0].id as u64;
            let home = self.storage.settings.home();
            self.tabs[0].navigate(home, true, &mut self.storage);
            self.refresh_after_tab_switch();
            self.needs_redraw = true;
            return;
        }
        let mut removed = self.tabs.remove(index);
        if let Some(gid) = removed.group_id
            && !self.tabs.iter().any(|t| t.group_id == Some(gid))
        {
            self.tab_groups.retain(|g| g.id != gid);
        }
        let mut retired_scopes = Vec::new();
        removed.collect_cache_scopes(&mut retired_scopes);
        let profile_scope = self.storage.resource_cache_scope();
        let mut live_scopes = vec![profile_scope];
        for tab in &self.tabs {
            tab.collect_cache_scopes(&mut live_scopes);
        }
        // Opaque popup scopes and the removed tab's embedded-frame scopes are
        // released once no live tab owns them.
        crate::resource_cache::release_ephemeral_scopes(&retired_scopes, &live_scopes);
        // The host (L2) ranges of the removed tab tree are owned by the tab's
        // UI-process token; drop all of its ephemeral artifacts now.
        crate::resource_cache_host::release_ephemeral_scopes(removed.ephemeral_owner());
        for (opener_tab_id, opener_nav_gen, popup_id) in
            removed.opener.into_iter().chain(removed.popup_aliases.iter().copied())
        {
            if let Some(opener) = self
                .tabs
                .iter_mut()
                .find(|t| t.id == opener_tab_id && t.nav_generation == opener_nav_gen)
            {
                opener.notify_popup_closed(opener_nav_gen, popup_id);
            }
        }
        for tab in &mut self.tabs {
            let mut removed_aliases = Vec::new();
            tab.popup_aliases.retain(|&(oid, ogen, pid)| {
                if oid == removed.id {
                    removed_aliases.push((oid, ogen, pid));
                    false
                } else {
                    true
                }
            });
            for (oid, ogen, pid) in removed_aliases {
                tab.popup_alias_origins.remove(&(oid, ogen, pid));
                tab.notify_opener_closed(oid, ogen, pid);
            }
            if tab.named_opener.is_some_and(|(oid, _)| oid == removed.id) {
                tab.named_opener = None;
            }
            if let Some((opener_tab_id, opener_nav_gen, popup_id)) = tab.opener
                && opener_tab_id == removed.id
            {
                tab.opener = None;
                tab.notify_opener_closed(opener_tab_id, opener_nav_gen, popup_id);
            }
        }
        self.http.cache.on_tab_closed(removed.id);
        self.devtools_console.remove(removed.id);
        self.devtools_network.remove(removed.id);
        if let Some(handle) = removed.stop_renderer() {
            self.retiring.push(handle);
        }
        self.reap_renderers();
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        } else if index < self.active_tab {
            self.active_tab -= 1;
        }
        self.sync_popup_window_names();
        if closing_active { self.refresh_after_tab_switch(); }
        self.needs_redraw = true;
    }

    pub fn reopen_closed_tab(&mut self) -> bool {
        if let Some(url) = self.closed_tabs.pop() {
            self.open_new_tab(url, true);
            true
        } else {
            false
        }
    }

    pub fn toggle_theme(&mut self, window: &mut PlatformWindow) {
        self.storage.settings.dark_mode = !self.storage.settings.dark_mode;
        let dark = self.storage.settings.dark_mode;
        self.settings_saved = self.storage.save_settings();
        window.set_dark_mode(dark);
        self.http.set_dark_mode(dark);

        for tab in &mut self.tabs {
            tab.change_theme(dark);
            if tab.url.scheme == "about" {
                tab.reload(&mut self.storage);
            } else {
                tab.needs_style_and_layout = true;
                tab.needs_repaint = true;
            }
        }
        self.needs_redraw = true;
    }

    pub fn set_language(&mut self, lang: crate::i18n::Language, window: &mut PlatformWindow) {
        self.storage.settings.language = lang;
        self.settings_saved = self.storage.save_settings();
        self.http.set_accept_language(lang.accept_language_header());
        for tab in &mut self.tabs {
            tab.change_language(lang);
            if matches!(tab.url.scheme.as_str(), "about" | "view-source") {
                tab.reload(&mut self.storage);
            }
        }
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
        window.set_title(&self.window_title());
    }

    pub fn set_reduced_motion(&mut self, pref: crate::storage::ReducedMotionPreference) {
        let previous_home_override = self.storage.settings.home_motion_override();
        self.storage.settings.reduced_motion = pref;
        let refresh_home = previous_home_override != self.storage.settings.home_motion_override();
        let effective = self.storage.settings.effective_reduced_motion();
        self.last_effective_reduced_motion = effective;
        self.last_reduced_motion_check = Some(Instant::now());
        for tab in &mut self.tabs {
            tab.change_reduced_motion(effective);
        }
        self.update_preferences(refresh_home);
        self.top_chrome_dirty = true;
    }

    fn sync_os_reduced_motion(&mut self) {
        if self.storage.settings.reduced_motion != crate::storage::ReducedMotionPreference::Auto {
            return;
        }
        if self
            .last_reduced_motion_check
            .is_some_and(|t| t.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        self.last_reduced_motion_check = Some(Instant::now());
        let effective = self.storage.settings.effective_reduced_motion();
        if effective != self.last_effective_reduced_motion {
            self.last_effective_reduced_motion = effective;
            for tab in &mut self.tabs {
                tab.change_reduced_motion(effective);
            }
            self.needs_redraw = true;
        }
    }

    fn sync_active_viewport(&mut self) {
        if self.is_fullscreen() {
            return;
        }
        self.chrome_layout = ChromeLayout::compute(
            self.painter.width as f32,
            self.painter.height as f32,
            self.tabs.len(),
            self.active_tab,
            &self.storage.bookmarks,
            self.storage.settings.show_bookmark_bar,
            if self.focus == ActiveFocus::Omnibox {
                &self.suggestions
            } else {
                &[]
            },
            self.show_find,
            self.show_devtools,
            self.show_site_info,
            self.context_menu.as_ref(),
            &mut self.fonts,
        ).for_page(&self.tabs[self.active_tab]);
        self.chrome_layout.apply_tab_extras(
            &self.tabs,
            self.active_tab,
            &self.tab_groups,
            self.storage.incognito,
            &mut self.fonts,
        );
        if self.storage.settings.vertical_tabs {
            self.chrome_layout.apply_vertical_tabs(
                self.painter.width as f32,
                self.painter.height as f32,
                self.storage.settings.show_bookmark_bar,
                &self.tabs,
                &self.tab_groups,
            );
        }
        let vp = self.chrome_layout.webpage_viewport;
        let dark = self.storage.settings.dark_mode;
        self.tabs[self.active_tab].set_viewport(vp.width, vp.height, dark);
        self.sync_console_view();
    }

    fn notify_active_devtools_panel(&mut self) {
        if self.tabs.is_empty() {
            return;
        }
        let visible = self.window_visible;
        let focused = visible && self.window_focused && self.focus == ActiveFocus::Page;
        let panel = (visible && self.show_devtools).then_some(self.devtools_tab);
        self.tabs[self.active_tab].prepare_panel(visible, focused, panel);
    }

    pub fn toggle_vertical_tabs(&mut self) {
        self.storage.settings.vertical_tabs = !self.storage.settings.vertical_tabs;
        self.storage.save_settings();
        self.sync_active_viewport();
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
    }

    pub fn attach_remote_debug(&mut self, bridge: crate::remote_debug::LiveDebugBridge) {
        self.remote_debug = Some(bridge);
        self.sync_remote_debug_targets();
    }

    pub fn sync_remote_debug_targets(&self) {
        let Some(bridge) = &self.remote_debug else {
            return;
        };
        let targets: Vec<crate::remote_debug::DebugTargetInfo> = self
            .tabs
            .iter()
            .map(|t| crate::remote_debug::DebugTargetInfo {
                id: format!("tab-{}", t.id),
                title: t.title.clone(),
                url: t.url.to_string(),
            })
            .collect();
        let cur = self.cur_tab();
        let nav_entries = vec![(cur.url.to_string(), cur.title.clone())];
        let mut a11y_json = String::from(r#"{"nodes":[]}"#);
        let mut dom_json = String::new();
        if let Some(doc) = cur.doc() {
            if let Some(layout) = cur.layout.as_deref() {
                let tree = ferrum_layout::a11y::build_a11y_tree(doc, layout, cur.interaction.focused);
                let items: Vec<String> = tree
                    .nodes
                    .iter()
                    .take(128)
                    .map(|n| {
                        format!(
                            r#"{{"nodeId":{},"role":"{:?}","name":"{}"}}"#,
                            n.id,
                            n.role,
                            crate::remote_debug::json_escape(&n.name)
                        )
                    })
                    .collect();
                a11y_json = format!(r#"{{"nodes":[{}]}}"#, items.join(","));
            }
            dom_json = format!(
                r#"{{"root":{{"nodeId":0,"nodeType":9,"childNodeCount":{}}}}}"#,
                doc.children(doc.root()).len()
            );
        }
        bridge.update_targets(targets, nav_entries, a11y_json, dom_json);
    }

    pub fn drain_remote_debug_commands(&mut self, window: &mut PlatformWindow) {
        let Some(bridge) = self.remote_debug.clone() else {
            return;
        };
        let cmds = bridge.drain_commands();
        if cmds.is_empty() {
            return;
        }
        for cmd in cmds {
            match cmd {
                crate::remote_debug::CdpCommand::RuntimeEvaluate { id, expression } => {
                    let reply = if let Some(js) = self.cur_tab_mut().js.as_mut() {
                        match js.eval_script_with_url(&expression, Some("cdp://runtime-evaluate")) {
                            Ok(val) => {
                                let text = js.format_console_val(&val, 0);
                                Ok(format!(
                                    r#"{{"result":{{"type":"string","value":"{}"}}}}"#,
                                    crate::remote_debug::json_escape(&text)
                                ))
                            }
                            Err(err) => Err((-32000, err)),
                        }
                    } else {
                        Err((-32000, String::from("No active JS runtime in tab")))
                    };
                    bridge.complete_command(id, reply);
                }
                crate::remote_debug::CdpCommand::PageNavigate { id, url } => {
                    self.navigate_active_from_string(&url, window);
                    bridge.complete_command(id, Ok(format!(r#"{{"frameId":"tab-{}"}}"#, self.cur_tab().id)));
                }
                crate::remote_debug::CdpCommand::DomGetDocument { id } => {
                    let count = self
                        .cur_tab()
                        .doc()
                        .map(|d| d.children(d.root()).len())
                        .unwrap_or(0);
                    bridge.complete_command(
                        id,
                        Ok(format!(r#"{{"root":{{"nodeId":0,"nodeType":9,"childNodeCount":{count}}}}}"#)),
                    );
                }
                crate::remote_debug::CdpCommand::DebuggerEnable { id } => {
                    if let Some(js) = self.cur_tab_mut().js.as_mut() {
                        js.debugger.set_enabled(true);
                    }
                    bridge.complete_command(id, Ok(String::from(r#"{"debuggerId":"ferrum-vm-1"}"#)));
                }
                crate::remote_debug::CdpCommand::DebuggerDisable { id } => {
                    if let Some(js) = self.cur_tab_mut().js.as_mut() {
                        js.debugger.set_enabled(false);
                    }
                    bridge.complete_command(id, Ok(String::from("{}")));
                }
                crate::remote_debug::CdpCommand::DebuggerSetBreakpointByUrl { id, url, line } => {
                    let bp_id = if let Some(js) = self.cur_tab_mut().js.as_mut() {
                        js.debugger.set_breakpoint(&url, line)
                    } else {
                        0
                    };
                    bridge.complete_command(
                        id,
                        Ok(format!(
                            r#"{{"breakpointId":"bp-{bp_id}","locations":[{{"lineNumber":{},"columnNumber":0}}]}}"#,
                            line.saturating_sub(1)
                        )),
                    );
                }
                crate::remote_debug::CdpCommand::DebuggerResume { id } => {
                    self.cur_tab_mut().debug_command(1);
                    bridge.complete_command(id, Ok(String::from("{}")));
                }
                crate::remote_debug::CdpCommand::DebuggerPause { id } => {
                    self.cur_tab_mut().debug_command(0);
                    bridge.complete_command(id, Ok(String::from("{}")));
                }
                crate::remote_debug::CdpCommand::DebuggerStepOver { id } => {
                    self.cur_tab_mut().debug_command(2);
                    bridge.complete_command(id, Ok(String::from("{}")));
                }
            }
        }
        self.sync_remote_debug_targets();
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
    }

    pub fn offer_password_prompt(&mut self, prompt: crate::storage::passwords::PasswordPrompt) {
        if self.storage.incognito {
            return;
        }
        self.pending_password_prompt = Some(prompt);
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
    }

    pub fn accept_password_prompt(&mut self) -> Result<(), String> {
        let Some(prompt) = self.pending_password_prompt.take() else {
            return Ok(());
        };
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
        self.storage.passwords.accept_prompt(prompt)
    }

    pub fn dismiss_password_prompt(&mut self) {
        if let Some(prompt) = self.pending_password_prompt.take() {
            self.storage.passwords.dismiss_prompt(prompt);
            self.top_chrome_dirty = true;
            self.needs_redraw = true;
        }
    }

    pub fn trigger_autofill_suggestion(&mut self) -> crate::storage::passwords::AutofillResult {
        let Some((_, username)) = self.autofill_suggestion.take() else {
            return crate::storage::passwords::AutofillResult::NoCredentials;
        };
        let idx = self.active_tab;
        let res = self.tabs[idx].autofill_saved_credentials(&self.storage, Some(&username));
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
        res
    }

    fn toggle_devtools(&mut self) {
        self.show_devtools = !self.show_devtools;
        self.cancel_console_drags();
        if !self.show_devtools
            && matches!(
                self.focus,
                ActiveFocus::ConsoleRepl | ActiveFocus::ConsoleOutput
            )
        {
            self.focus = ActiveFocus::Page;
        }
        self.sync_active_viewport();
        self.notify_active_devtools_panel();
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
    }

    fn cancel_console_drags(&mut self) -> bool {
        self.dragging_console_scrollbar = None;
        self.dragging_repl = false;
        self.devtools_console.cancel_all_drags()
    }

    fn has_console_edge_autoscroll(&self) -> bool {
        self.show_devtools
            && self.devtools_tab == DevToolsTab::Console
            && self.active_console_view().is_some_and(|v| {
                v.needs_edge_autoscroll(self.chrome_layout.devtools_console_rect, self.mouse_pos.1)
            })
    }

    fn sync_console_view(&mut self) {
        if !self.show_devtools || self.devtools_tab != DevToolsTab::Console {
            return;
        }
        let tab = &self.tabs[self.active_tab];
        let tab_id = tab.id;
        let nav_gen = tab.nav_generation;
        let info = tab.inspector(DevToolsTab::Console);
        let viewport = self.chrome_layout.devtools_console_rect;
        let view = self.devtools_console.get_or_default_mut(tab_id);
        let stale_non_console = info.console.is_empty()
            && (!info.rows.is_empty() || !info.network.is_empty() || info.node.is_some());
        if stale_non_console {
            view.sync_viewport_only(viewport, &mut self.fonts);
        } else {
            view.sync(nav_gen, &info.console, viewport, &mut self.fonts);
        }
        let track = self.chrome_layout.devtools_console_scrollbar_track;
        self.chrome_layout.devtools_console_scrollbar_thumb = view
            .scrollbar_thumb(track, viewport.height)
            .unwrap_or_default();
        let btns = crate::ui::console::toolbar_buttons(
            self.chrome_layout.devtools_console_toolbar,
            self.storage.settings.language,
            &mut self.fonts,
        );
        self.chrome_layout.devtools_console_copy_btn = btns.copy_btn;
        self.chrome_layout.devtools_console_copy_all_btn = btns.copy_all_btn;
        self.chrome_layout.devtools_console_clear_btn = btns.clear_btn;
    }

    fn active_console_view(&self) -> Option<&crate::ui::console::ConsoleViewState> {
        self.devtools_console.get(self.cur_tab().id)
    }

    fn copy_console_selection(&mut self) -> bool {
        self.sync_console_view();
        if let Some(text) = self
            .devtools_console
            .get(self.cur_tab().id)
            .and_then(|v| v.selected_text())
        {
            Clipboard::set_text(&text);
            true
        } else {
            false
        }
    }

    fn copy_console_all(&mut self) -> bool {
        self.sync_console_view();
        if let Some(text) = self
            .devtools_console
            .get(self.cur_tab().id)
            .and_then(|v| v.all_text())
        {
            Clipboard::set_text(&text);
            true
        } else {
            false
        }
    }

    fn clear_console_view(&mut self) {
        let tab_id = self.tabs[self.active_tab].id;
        self.tabs[self.active_tab].clear_console();
        self.devtools_console.get_or_default_mut(tab_id).clear();
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
    }

    fn open_console_context_menu(&mut self, x: f32, y: f32) {
        self.show_site_info = false;
        self.sync_console_view();
        let (has_sel, has_entries) = self
            .active_console_view()
            .map_or((false, false), |v| (v.has_selection(), v.has_entries()));
        let s = self.storage.settings.language.strings();
        let mut items: Vec<(String, ContextMenuAction)> = Vec::new();
        if has_sel {
            items.push((
                s.devtools_console_copy.to_owned(),
                ContextMenuAction::ConsoleCopySelection,
            ));
        }
        if has_entries {
            items.push((
                s.devtools_console_select_all.to_owned(),
                ContextMenuAction::ConsoleSelectAll,
            ));
            items.push((
                s.devtools_console_copy_all.to_owned(),
                ContextMenuAction::ConsoleCopyAll,
            ));
            items.push((
                s.devtools_console_clear.to_owned(),
                ContextMenuAction::ConsoleClear,
            ));
        }
        if items.is_empty() {
            return;
        }
        self.context_menu = Some(ContextMenu {
            x,
            y,
            items,
            page: None,
            selected: None,
            hints: Vec::new(),
            scroll: 0,
        });
        self.chrome_layout.context_menu_rows.clear();
        self.chrome_layout.context_menu_indices.clear();
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
    }

    fn update_omnibox_suggestions(&mut self) {
        self.suggestions.clear();
        self.selected_suggestion = None;
        let q = self.omnibox.text.trim().to_lowercase();
        if q.is_empty() {
            return;
        }

        let lang = self.storage.settings.language;
        let s = lang.strings();
        let builtins = [
            (s.omnibox_home, "about:home"),
            (s.webgl_title, "about:webgl"),
            (s.wasm_title, "about:wasm"),
            (s.demo_title, "about:demo"),
            (s.bookmarks, "about:bookmarks"),
            (s.browsing_history, "about:history"),
            (s.downloads, "about:downloads"),
            (s.omnibox_cache, "about:cache"),
            (s.settings, "about:settings"),
            (s.help_title, "about:help"),
            (s.about_title, "about:ferrum"),
        ];
        for (t, u) in builtins {
            if u.contains(&q) || t.to_lowercase().contains(&q) {
                self.suggestions.push((t.to_owned(), u.to_owned()));
            }
        }
        self.suggestions.truncate(6);
        let bookmarks = self.storage.bookmarks.iter().map(|b| (&b.title, &b.url));
        let history = self.storage.history.iter().rev().map(|h| (&h.title, &h.url));
        for (title, raw) in bookmarks.chain(history) {
            if self.suggestions.len() >= 6 { break; }
            if let Some((title, url)) = crate::storage::links::suggested(title, raw, &q, lang)
                && !self.suggestions.iter().any(|(_, u)| u == &url)
            {
                self.suggestions.push((title, url));
            }
        }
    }

    pub fn tick(&mut self, window: &mut PlatformWindow) {
        if self.should_quit {return;}
        self.reap_renderers();
        self.finish_cleanup(false);
        self.sync_download_tasks();
        self.storage.merge_tab_updates();
        self.sync_os_reduced_motion();
        self.sync_fullscreen(window);
        let gpu_capable = window.supports_gpu_video_overlay();
        if self.gpu_video_overlay != gpu_capable {
            self.gpu_video_overlay = gpu_capable;
            self.top_chrome_dirty = true;
            self.needs_redraw = true;
        }
        let allow_gpu_video = self.gpu_video_overlay;
        let mut new_tabs = Vec::new();
        let mut popup_ops = Vec::new();
        let mut title_changed = false;
        let mut preferences = false;

        for (idx, tab) in self.tabs.iter_mut().enumerate() {
            let active = idx == self.active_tab;
            let visible = active && self.window_visible;
            let focused = visible && self.window_focused && self.focus==ActiveFocus::Page;
            let loading = tab.is_loading();
            let had_link = tab.hovered_link.is_some();
            let tab_id = tab.id;
            tab.configure_gpu_video(allow_gpu_video);
            tab.prepare_panel(visible,focused,(visible && self.show_devtools).then_some(self.devtools_tab));
            let pre_tick_gen = tab.nav_generation;
            match tab.tick(&mut self.storage) {
                TabAction::OpenNewTab(req) => new_tabs.push(((tab_id, pre_tick_gen), req, false)),
                TabAction::TitleOrUrlChanged => {
                    title_changed |= active;
                    self.top_chrome_dirty = true;
                    self.needs_redraw = true;
                }
                _ => {}
            }
            new_tabs.extend(
                tab.opened_by_page()
                    .into_iter()
                    .map(|(issuing_gen, req, focus)| ((tab_id, issuing_gen), req, focus && active)),
            );
            popup_ops.extend(
                tab.take_popup_ops()
                    .into_iter()
                    .map(|(issuing_gen, seq, op)| ((tab_id, issuing_gen), seq, op)),
            );
            if std::mem::take(&mut tab.preferences_pending) && focused
                && tab.url.scheme == "about" && tab.url.opaque.as_deref() == Some("settings")
            {
                preferences = true;
            }
            // The last network response can arrive together with a partial
            // content update. Reusing the old toolbar in that frame would
            // leave Stop and the progress bar visible until the next input.
            if loading != tab.is_loading() {
                self.top_chrome_dirty = true;
                self.needs_redraw = true;
            } else if active && (had_link != tab.hovered_link.is_some() || tab.hovered_link != self.last_present_hovered_link) {
                self.needs_redraw = true;
            }
            if active && tab.needs_repaint {
                self.needs_redraw = true;
            }
        }

        self.sync_popup_window_names();
        self.check_panel();
        if preferences && !self.is_fullscreen() && self.context_menu.is_none() {
            self.open_menu(crate::ui::MenuPage::Preferences, Some(1));
        }
        self.apply_popup_batch(new_tabs, popup_ops);
        self.sync_popup_window_names();
        let (x, y) = self.mouse_pos;
        if self.has_console_edge_autoscroll() {
            self.sync_console_view();
            let vp = self.chrome_layout.devtools_console_rect;
            let tab_id = self.cur_tab().id;
            if self
                .devtools_console
                .get_or_default_mut(tab_id)
                .tick_edge_autoscroll(vp, x, y, Instant::now(), &mut self.fonts)
            {
                self.top_chrome_dirty = true;
                self.needs_redraw = true;
            }
        }
        if self.chrome_layout.webpage_viewport.contains(x,y)
            && !self.is_point_in_floating_ui(x,y)
            && self.dragging_scrollbar.is_none()
            && self.dragging_console_scrollbar.is_none()
            && self.active_console_view().is_none_or(|v| v.drag_mode.is_none())
            && let Some(cursor)=self.cur_tab().page_cursor(x,y) {
            window.set_cursor(cursor);
        }
        self.sync_fullscreen(window);
        self.finish_page_menu();
        if title_changed {
            self.sync_omnibox_from_active_tab();
            window.set_title(&self.window_title());
            self.needs_redraw = true;
        } else {
            self.sync_cache_active_tab();
        }
        if self.show_devtools {
            let _ = self.cur_tab_mut().process_memory_bytes();
        }
        if self.show_devtools && !self.needs_redraw {
            let now = Instant::now();
            let elapsed = now.saturating_duration_since(self.last_telemetry_redraw);
            if (elapsed >= Duration::from_millis(100) && self.cur_tab().live_stall_ms(now) >= 120)
                || (elapsed >= Duration::from_millis(250) && self.cur_tab().pending_total_net() > 0)
            {
                self.last_telemetry_redraw = now;
                self.top_chrome_dirty = true;
                self.needs_redraw = true;
            }
        }
        if self.cur_tab().is_loading()
            && !self.needs_redraw
            && self.last_loading_redraw.elapsed() >= Duration::from_millis(33)
        {
            self.top_chrome_dirty = true;
            self.needs_redraw = true;
        }
        let cur_focused = self.cur_tab().interaction.focused;
        if cur_focused != self.last_focused_node {
            self.last_focused_node = cur_focused;
            self.reset_caret_blink();
            self.top_chrome_dirty = true;
            self.needs_redraw = true;
        }
        let has_caret = matches!(
            self.focus,
            ActiveFocus::Omnibox | ActiveFocus::FindBar | ActiveFocus::ConsoleRepl
        ) || cur_focused.is_some();
        if has_caret {
            let caret_on = self.caret_is_visible();
            if caret_on != self.last_caret_on {
                self.last_caret_on = caret_on;
                self.top_chrome_dirty = true;
                self.needs_redraw = true;
            }
        }
    }

    pub fn handle_event(&mut self, event: WindowEvent, window: &mut PlatformWindow) {
        self.update_page_menu_gesture(&event);
        if !matches!(event, WindowEvent::MouseMove { .. } | WindowEvent::MouseWheel { .. }) {
            self.top_chrome_dirty = true;
        }
        match event {
            WindowEvent::CloseRequested => {
                // Persist per-origin localStorage, cookies, bookmarks & history before shutdown
                self.shutdown();
            }
            WindowEvent::Resized { width, height, .. } => {
                if (width, height) != (self.painter.width, self.painter.height) {
                    self.preserve_presented_viewport_before_change(None);
                }
                self.painter.resize(width, height);
                self.sync_active_viewport();
                self.needs_redraw = true;
            }
            WindowEvent::RedrawRequested => {
                self.needs_redraw = true;
            }
            WindowEvent::VisibilityChanged(visible) => {
                self.window_visible=visible;
                if !visible {
                    self.page_pressed_buttons = 0;
                    self.tabs[self.active_tab].cancel_pointer_drag();
                }
                self.needs_redraw=visible;
            }
            WindowEvent::FocusChanged(focused) => {
                self.window_focused = focused;
                if !focused {
                    self.context_menu = None;
                    self.native_button = None;
                    self.page_pressed_buttons = 0;
                    self.menu_keys.clear();
                    self.exit_fullscreen(window);
                    self.dragging_scrollbar = None;
                    self.dragging_omnibox = false;
                    self.cancel_console_drags();
                    self.tabs[self.active_tab].cancel_pointer_drag();
                }
                self.needs_redraw = true;
            }
            WindowEvent::MouseMove { x, y, modifiers } => {
                let (prev_x, prev_y) = self.mouse_pos;
                if self.mouse_pos != (x,y) && let Some(menu) = &mut self.context_menu {
                    menu.selected = None;
                }
                let vp = self.chrome_layout.webpage_viewport;
                if vp.contains(self.mouse_pos.0, self.mouse_pos.1)
                    && (!vp.contains(x, y) || self.is_point_in_floating_ui(x, y) || self.over_exit(x, y))
                    && !self.tabs[self.active_tab].is_capturing_pointer()
                    && self.page_pressed_buttons == 0
                {
                    self.tabs[self.active_tab].handle_mouse_move(
                        vp, -1., -1., Modifiers::default(), &mut self.fonts,
                    );
                }
                self.mouse_pos = (x, y);

                if let Some(grab_offset) = self.dragging_scrollbar {
                    let track = self.chrome_layout.scrollbar_track;
                    let thumb_h = self.chrome_layout.scrollbar_thumb.height.max(24.0);
                    let avail = (track.height - thumb_h).max(1.0);
                    let frac = ((y - track.y - grab_offset) / avail).clamp(0.0, 1.0);
                    let max_sy = self.cur_tab().max_scroll_y();
                    let target_sy = if frac >= 0.9999 {
                        max_sy
                    } else if frac <= 0.0001 {
                        0.0
                    } else {
                        (frac * max_sy).round().clamp(0.0, max_sy)
                    };
                    self.cur_tab_mut().set_scroll_position(target_sy);
                    self.needs_redraw = true;
                    return;
                }

                if let Some(grab_offset) = self.dragging_console_scrollbar {
                    self.sync_console_view();
                    let track = self.chrome_layout.devtools_console_scrollbar_track;
                    let thumb_h = self
                        .chrome_layout
                        .devtools_console_scrollbar_thumb
                        .height
                        .clamp(0.0, track.height);
                    let avail = (track.height - thumb_h).max(1.0);
                    let frac = ((y - track.y - grab_offset) / avail).clamp(0.0, 1.0);
                    let vp_h = self.chrome_layout.devtools_console_rect.height;
                    let tab_id = self.cur_tab().id;
                    self.devtools_console
                        .get_or_default_mut(tab_id)
                        .set_scroll_fraction(frac, vp_h);
                    self.top_chrome_dirty = true;
                    self.needs_redraw = true;
                    return;
                }

                if self.dragging_omnibox {
                    let ob = self.chrome_layout.omnibox_rect;
                    self.omnibox.set_cursor_from_x(
                        x - (ob.x + 30.0),
                        &mut self.fonts,
                        crate::assets::FONT_UI,
                        crate::ui::ADDRESS_FONT_SIZE,
                        true,
                    );
                    self.needs_redraw = true;
                    return;
                }

                if self.dragging_repl {
                    let rr = self.chrome_layout.devtools_repl_rect;
                    self.repl_input.set_cursor_from_x(
                        x - (rr.x + 20.0),
                        &mut self.fonts,
                        crate::assets::FONT_UI,
                        12.5,
                        true,
                    );
                    self.needs_redraw = true;
                    return;
                }

                if self.show_devtools
                    && self.devtools_tab == DevToolsTab::Console
                    && self
                        .active_console_view()
                        .is_some_and(|v| v.drag_mode.is_some())
                {
                    self.sync_console_view();
                    let vp = self.chrome_layout.devtools_console_rect;
                    let tab_id = self.cur_tab().id;
                    if self
                        .devtools_console
                        .get_or_default_mut(tab_id)
                        .mouse_drag(vp, x, y, &mut self.fonts)
                    {
                        window.set_cursor(CursorIcon::Text);
                        self.top_chrome_dirty = true;
                        self.needs_redraw = true;
                        return;
                    }
                }

                let cursor = self.compute_hover_cursor(x, y, modifiers);
                window.set_cursor(cursor);
                let top_h = self.chrome_layout.webpage_viewport.y;
                let in_chrome = y < top_h || prev_y < top_h;
                let in_floating = self.is_point_in_floating_ui(x, y)
                    || self.is_point_in_floating_ui(prev_x, prev_y)
                    || self.over_exit(x, y)
                    || self.over_exit(prev_x, prev_y);
                let in_scrollbar = self.chrome_layout.scrollbar_track.contains(x, y)
                    || self.chrome_layout.scrollbar_track.contains(prev_x, prev_y);
                let in_devtools = self.show_devtools
                    && (self.chrome_layout.devtools_rect.contains(x, y)
                        || self.chrome_layout.devtools_rect.contains(prev_x, prev_y));
                if in_chrome
                    || in_floating
                    || in_devtools
                {
                    self.top_chrome_dirty = true;
                    self.needs_redraw = true;
                } else if in_scrollbar || self.cur_tab().needs_repaint {
                    self.needs_redraw = true;
                }
            }
            WindowEvent::MouseDown {
                button,
                x,
                y,
                modifiers,
            } => {
                self.mouse_pos = (x, y);
                self.reset_caret_blink();
                if !self.is_fullscreen() && (self.context_menu.is_some()
                    || self.is_point_in_floating_ui(x,y)
                    || !self.chrome_layout.webpage_viewport.contains(x,y))
                {
                    self.native_button = Some(button);
                } else if self.native_button == Some(button) {
                    self.native_button = None;
                }
                self.handle_mouse_down(button, x, y, modifiers, window);
            }
            WindowEvent::MouseUp {
                button,
                x,
                y,
                modifiers,
            } => {
                self.mouse_pos = (x, y);
                self.dragging_scrollbar = None;
                self.dragging_omnibox = false;
                if self.cancel_console_drags() {
                    self.top_chrome_dirty = true;
                    self.needs_redraw = true;
                }
                if self.native_button == Some(button) {
                    self.native_button = None;
                    return;
                }

                let bit = match button {
                    MouseButton::Left => 1,
                    MouseButton::Right => 2,
                    MouseButton::Middle => 4,
                };
                let had_page_press = (self.page_pressed_buttons & bit) != 0;
                self.page_pressed_buttons &= !bit;
                let vp = self.chrome_layout.webpage_viewport;
                let inside_vp = vp.contains(x, y) && !self.is_point_in_floating_ui(x, y);
                if inside_vp || had_page_press || self.tabs[self.active_tab].is_capturing_pointer() {
                    self.sync_popup_window_names();
                    let menu = if inside_vp {
                        self.release_page_menu(button, x, y)
                    } else {
                        self.pending_page_menu = None;
                        None
                    };
                    let tab_id = self.tabs[self.active_tab].id;
                    let pre_click_gen = self.tabs[self.active_tab].nav_generation;
                    let action = self.tabs[self.active_tab].release_mouse(
                        vp,
                        button,
                        x,
                        y,
                        modifiers,
                        &mut self.storage,
                        menu,
                    );
                    let extra_opened = self.tabs[self.active_tab].opened_by_page();
                    let extra_ops = self.tabs[self.active_tab].take_popup_ops();
                    let mut batch_opens = Vec::with_capacity(extra_opened.len() + 1);
                    match action {
                        TabAction::OpenNewTab(req) => {
                            batch_opens.push(((tab_id, pre_click_gen), req, true));
                        }
                        TabAction::TitleOrUrlChanged => {
                            self.sync_omnibox_from_active_tab();
                            window.set_title(&self.window_title());
                        }
                        TabAction::None => {}
                    }
                    for (issuing_gen, req, focus) in extra_opened {
                        batch_opens.push(((tab_id, issuing_gen), req, focus));
                    }
                    let batch_ops = extra_ops
                        .into_iter()
                        .map(|(issuing_gen, seq, op)| ((tab_id, issuing_gen), seq, op))
                        .collect();
                    self.apply_popup_batch(batch_opens, batch_ops);
                    self.sync_popup_window_names();
                    self.finish_page_menu();
                    self.needs_redraw = true;
                } else {
                    self.pending_page_menu = None;
                    self.tabs[self.active_tab].cancel_pointer_drag();
                }
            }
            WindowEvent::MouseWheel {
                delta_x,
                delta_y,
                x,
                y,
                modifiers,
            } => {
                self.mouse_pos = (x, y);
                if let Some(menu) = &mut self.context_menu {
                    let win_h = self.painter.height as f32;
                    if delta_y != 0.0 && menu.is_scrollable(win_h) {
                        let steps = if delta_y > 0.0 { -2 } else { 2 };
                        let prev = menu.scroll;
                        menu.scroll_by(steps, win_h);
                        if menu.scroll != prev {
                            menu.selected = None;
                            self.chrome_layout.context_menu_rows.clear();
                            self.chrome_layout.context_menu_indices.clear();
                            self.top_chrome_dirty = true;
                            self.needs_redraw = true;
                        }
                    }
                    return;
                }
                if self.is_point_in_floating_ui(x,y) {
                    return;
                }
                if self.show_devtools && self.chrome_layout.devtools_rect.contains(x, y) {
                    if !modifiers.ctrl && delta_y != 0.0 {
                        match self.devtools_tab {
                            DevToolsTab::Console => {
                                self.sync_console_view();
                                let vp_h = self.chrome_layout.devtools_console_rect.height;
                                let tab_id = self.cur_tab().id;
                                if self
                                    .devtools_console
                                    .get_or_default_mut(tab_id)
                                    .scroll_by(-delta_y * 48.0, vp_h)
                                {
                                    self.top_chrome_dirty = true;
                                    self.needs_redraw = true;
                                }
                            }
                            DevToolsTab::Network => {
                                let steps = if delta_y > 0.0 { -3 } else { 3 };
                                let max_scroll =
                                    self.chrome_layout.devtools_network_hits.max_scroll;
                                let tab_id = self.cur_tab().id;
                                if self
                                    .devtools_network
                                    .get_or_default_mut(tab_id)
                                    .scroll_by(steps, max_scroll)
                                {
                                    self.top_chrome_dirty = true;
                                    self.needs_redraw = true;
                                }
                            }
                            DevToolsTab::Performance => {
                                let steps = if delta_y > 0.0 { -2 } else { 2 };
                                let max_scroll =
                                    self.chrome_layout.devtools_perf_hits.max_long_task_scroll;
                                if self.perf_state.scroll_long_tasks(steps, max_scroll) {
                                    self.top_chrome_dirty = true;
                                    self.needs_redraw = true;
                                }
                            }
                            DevToolsTab::Sources => {
                                let tab_id = self.cur_tab().id;
                                let max_scroll = self.chrome_layout.devtools_sources_hits.max_scroll;
                                let v = self.devtools_sources.get_or_default_mut(tab_id);
                                let next = if delta_y > 0.0 {
                                    v.scroll.saturating_sub(3)
                                } else {
                                    (v.scroll + 3).min(max_scroll)
                                };
                                if next != v.scroll {
                                    v.scroll = next;
                                    self.top_chrome_dirty = true;
                                    self.needs_redraw = true;
                                }
                            }
                            DevToolsTab::Application => {
                                let tab_id = self.cur_tab().id;
                                let max_scroll = self.chrome_layout.devtools_app_hits.max_scroll;
                                let v = self.devtools_app.get_or_default_mut(tab_id);
                                let next = if delta_y > 0.0 {
                                    v.scroll.saturating_sub(3)
                                } else {
                                    (v.scroll + 3).min(max_scroll)
                                };
                                if next != v.scroll {
                                    v.scroll = next;
                                    self.top_chrome_dirty = true;
                                    self.needs_redraw = true;
                                }
                            }
                            DevToolsTab::Accessibility => {
                                let tab_id = self.cur_tab().id;
                                let max_scroll = self.chrome_layout.devtools_a11y_hits.max_scroll;
                                let v = self.devtools_a11y.get_or_default_mut(tab_id);
                                let next = if delta_y > 0.0 {
                                    v.scroll.saturating_sub(3)
                                } else {
                                    (v.scroll + 3).min(max_scroll)
                                };
                                if next != v.scroll {
                                    v.scroll = next;
                                    self.top_chrome_dirty = true;
                                    self.needs_redraw = true;
                                }
                            }
                            DevToolsTab::Elements => {}
                        }
                    }
                    return;
                }
                if modifiers.ctrl {
                    let cur_z = self.cur_tab().zoom;
                    self.cur_tab_mut().set_zoom(cur_z + delta_y * 0.1);
                    self.top_chrome_dirty = true;
                } else {
                    let vp = self.chrome_layout.webpage_viewport;
                    // WM_MOUSEHWHEEL is positive towards the right. Shift
                    // redirects a conventional vertical wheel to that axis.
                    let (dx, dy) = if modifiers.shift && delta_x == 0. {
                        (-delta_y * 48., 0.)
                    } else if self.os_wheel_enabled {
                        let vy = self.wheel_speed.scale_vertical_delta(
                            -delta_y,
                            vp.height,
                            Instant::now(),
                        );
                        (delta_x * 48., vy)
                    } else {
                        (delta_x * 48., -delta_y * 64.)
                    };
                    self.cur_tab_mut().scroll_at_with_modifiers(vp, x, y, dx, dy, modifiers);
                }
                if !self.cur_tab().is_remote() || self.cur_tab().needs_repaint {
                    self.needs_redraw = true;
                }
            }
            WindowEvent::KeyDown {
                key,
                code,
                key_code,
                modifiers,
                repeat,
            } => {
                self.reset_caret_blink();
                self.handle_key_down(key, &code, key_code, modifiers, repeat, window);
            }
            WindowEvent::CharInput(ch) => {
                if self.context_menu.is_some() || (ch == ' ' && self.menu_keys.contains(&Key::Space)) {
                    return;
                }
                self.reset_caret_blink();
                match self.focus {
                    ActiveFocus::Omnibox => {
                        self.omnibox.insert_str(&ch.to_string());
                        self.update_omnibox_suggestions();
                        self.needs_redraw = true;
                    }
                    ActiveFocus::FindBar => {
                        self.find_input.insert_str(&ch.to_string());
                        let q = self.find_input.text.clone();
                        self.cur_tab_mut().update_find_query(&q);
                        self.needs_redraw = true;
                    }
                    ActiveFocus::ConsoleRepl => {
                        self.repl_input.insert_str(&ch.to_string());
                        self.needs_redraw = true;
                    }
                    ActiveFocus::ConsoleOutput => {}
                    ActiveFocus::Page => {
                        if self.cur_tab_mut().handle_char_input(ch) {
                            self.needs_redraw = true;
                        }
                    }
                }
            }
            WindowEvent::KeyUp { key, code, key_code, modifiers } => {
                if let Some(i) = self.menu_keys.iter().position(|k| *k == key) {
                    self.menu_keys.swap_remove(i);
                    return;
                }
                if self.context_menu.is_none() && self.focus == ActiveFocus::Page {
                    self.cur_tab_mut().handle_key_up(key, &code, key_code, modifiers);
                }
            }
        }
    }

    fn is_point_in_floating_ui(&self, x: f32, y: f32) -> bool {
        let cl = &self.chrome_layout;
        if self.focus == ActiveFocus::Omnibox
            && cl.suggestion_rows.iter().any(|(r, _)| r.contains(x, y))
        {
            return true;
        }
        if self.show_find && cl.find_box_rect.contains(x, y) {
            return true;
        }
        if self.show_site_info && cl.site_info_rect.contains(x, y) {
            return true;
        }
        if self.context_menu.is_some() {
            return true;
        }
        false
    }

    fn compute_hover_cursor(&mut self, x: f32, y: f32, mods: Modifiers) -> CursorIcon {
        if self.over_exit(x,y) { return CursorIcon::Pointer; }
        let cl = &self.chrome_layout;
        if self.show_site_info && cl.site_info_rect.contains(x,y) {
            return if self.panel.as_ref().is_some_and(|p|p.button(cl,x,y)) {
                CursorIcon::Pointer
            } else {CursorIcon::Default}
        }
        if self.context_menu.is_some() {
            return if cl.context_menu_rect.contains(x, y) || cl.menu_btn.contains(x, y) {
                CursorIcon::Pointer
            } else {
                CursorIcon::Default
            };
        }
        if self.tabs[self.active_tab].is_capturing_pointer() || self.page_pressed_buttons != 0 {
            let vp = cl.webpage_viewport;
            return self.tabs[self.active_tab].handle_mouse_move(vp, x, y, mods, &mut self.fonts);
        }
        if cl.omnibox_rect.contains(x, y)
            && !cl.star_btn.contains(x, y)
            && !cl.lock_btn.contains(x, y)
        {
            return CursorIcon::Text;
        }
        if self.show_find
            && cl.find_box_rect.contains(x, y)
            && !cl.find_prev_btn.contains(x, y)
            && !cl.find_next_btn.contains(x, y)
            && !cl.find_close_btn.contains(x, y)
        {
            return CursorIcon::Text;
        }
        if self.show_devtools && cl.devtools_rect.contains(x, y) {
            if cl.devtools_tab_btns.iter().any(|r| r.contains(x, y)) {
                return CursorIcon::Pointer;
            }
            if self.devtools_tab == DevToolsTab::Console {
                if cl.devtools_repl_rect.contains(x, y) {
                    return CursorIcon::Text;
                }
                if cl.devtools_console_copy_btn.contains(x, y) {
                    return if self
                        .active_console_view()
                        .is_some_and(|v| v.has_selection())
                    {
                        CursorIcon::Pointer
                    } else {
                        CursorIcon::Default
                    };
                }
                if cl.devtools_console_copy_all_btn.contains(x, y)
                    || cl.devtools_console_clear_btn.contains(x, y)
                {
                    return if self
                        .active_console_view()
                        .is_some_and(|v| v.has_entries())
                    {
                        CursorIcon::Pointer
                    } else {
                        CursorIcon::Default
                    };
                }
                if cl.devtools_console_scrollbar_track.contains(x, y) {
                    return CursorIcon::Default;
                }
                if cl.devtools_console_rect.contains(x, y) {
                    return CursorIcon::Text;
                }
            } else if self.devtools_tab == DevToolsTab::Network {
                let nh = &cl.devtools_network_hits;
                if nh.clear_btn.contains(x, y)
                    || nh.preserve_btn.contains(x, y)
                    || nh.filter_btns.iter().any(|(r, _)| r.contains(x, y))
                    || nh.row_hits.iter().any(|(r, _)| r.contains(x, y))
                {
                    return CursorIcon::Pointer;
                }
            } else if self.devtools_tab == DevToolsTab::Performance
                && cl.devtools_perf_hits.clear_btn.contains(x, y)
            {
                return CursorIcon::Pointer;
            } else if self.devtools_tab == DevToolsTab::Sources {
                let sh = &cl.devtools_sources_hits;
                if sh.pause_btn.contains(x, y)
                    || sh.resume_btn.contains(x, y)
                    || sh.step_over_btn.contains(x, y)
                    || sh.step_into_btn.contains(x, y)
                    || sh.step_out_btn.contains(x, y)
                    || sh.source_rows.iter().any(|(r, _)| r.contains(x, y))
                    || sh.line_rows.iter().any(|(r, _, _)| r.contains(x, y))
                {
                    return CursorIcon::Pointer;
                }
            }
            return CursorIcon::Default;
        }
        if y < cl.webpage_viewport.y || self.is_point_in_floating_ui(x, y) {
            if cl.new_tab_btn.contains(x, y)
                || cl.back_btn.contains(x, y)
                || cl.fwd_btn.contains(x, y)
                || cl.reload_btn.contains(x, y)
                || cl.home_btn.contains(x, y)
                || cl.star_btn.contains(x, y)
                || cl.lock_btn.contains(x, y)
                || cl.find_btn.contains(x, y)
                || cl.theme_btn.contains(x, y)
                || cl.menu_btn.contains(x, y)
                || (cl.profile_btn.width > 0.0 && cl.profile_btn.contains(x, y))
                || cl.tab_group_pills.iter().any(|(_, r)| r.contains(x, y))
                || cl.devtools_btn.contains(x, y)
                || cl.zoom_out_btn.contains(x, y)
                || cl.zoom_reset_btn.contains(x, y)
                || cl.zoom_in_btn.contains(x, y)
                || cl.tab_rects.iter().any(|(_, tr, _)| tr.contains(x, y))
                || cl.bookmark_chips.iter().any(|(cr, _)| cr.contains(x, y))
                || cl.suggestion_rows.iter().any(|(sr, _)| sr.contains(x, y))
                || cl.context_menu_rows.iter().any(|(rr, _)| rr.contains(x, y))
            {
                return CursorIcon::Pointer;
            }
            return CursorIcon::Default;
        }

        let vp = cl.webpage_viewport;
        if vp.contains(x, y) {
            return self.tabs[self.active_tab].handle_mouse_move(vp, x, y, mods, &mut self.fonts);
        }
        CursorIcon::Default
    }

    fn handle_mouse_down(
        &mut self,
        button: MouseButton,
        x: f32,
        y: f32,
        mods: Modifiers,
        window: &mut PlatformWindow,
    ) {
        if self.is_fullscreen() {
            self.fullscreen_click(window,button,x,y,mods);
            return;
        }
        // The native overlay owns all input within its bounds.
        if self.show_site_info && self.chrome_layout.site_info_rect.contains(x,y) {
            self.handle_panel_click(button,x,y,window);
            return;
        }
        // 0. Dismiss site-info overlay on any click outside it (except lock button, which toggles it)
        if self.show_site_info
            && !self.chrome_layout.site_info_rect.contains(x, y)
            && !self.chrome_layout.lock_btn.contains(x, y)
        {
            self.show_site_info = false;
            self.needs_redraw = true;
        }

        if self.menu_pointer(button, x, y, window) {
            return;
        }
        if button == MouseButton::Left && self.chrome_layout.menu_btn.contains(x,y) {
            self.open_menu(crate::ui::MenuPage::Main, None);
            return;
        }
        if button == MouseButton::Left
            && self.chrome_layout.profile_btn.width > 0.0
            && self.chrome_layout.profile_btn.contains(x, y)
        {
            self.open_menu(crate::ui::MenuPage::Profiles, None);
            return;
        }
        if button == MouseButton::Left
            && let Some((gid, _)) = self
                .chrome_layout
                .tab_group_pills
                .iter()
                .find(|(_, r)| r.contains(x, y))
                .copied()
        {
            self.toggle_group_collapsed(gid);
            return;
        }

        if button == MouseButton::Right
            && (!self.chrome_layout.webpage_viewport.contains(x, y) || self.is_point_in_floating_ui(x, y))
        {
            if let Some((tab_idx, _, _)) = self
                .chrome_layout
                .tab_rects
                .iter()
                .find(|(_, tr, _)| tr.contains(x, y))
                .copied()
            {
                self.open_tab_context_menu(tab_idx, x, y);
                return;
            }
            if self.show_devtools
                && self.devtools_tab == DevToolsTab::Console
                && self.chrome_layout.devtools_console_rect.contains(x, y)
            {
                self.focus = ActiveFocus::ConsoleOutput;
                self.open_console_context_menu(x, y);
                return;
            }
            self.open_context_menu(x, y, None);
            return;
        }

        // 2. Omnibox Autocomplete Dropdown
        if self.focus == ActiveFocus::Omnibox && button == MouseButton::Left {
            let hit_sug = self
                .chrome_layout
                .suggestion_rows
                .iter()
                .find(|(r, _)| r.contains(x, y))
                .map(|(_, u)| u.clone());
            if let Some(target_str) = hit_sug {
                self.navigate_active_from_string(&target_str, window);
                return;
            }
        }

        // 4. Custom Titlebar Window Controls (`—`, `□`, `✕`) & Tab Strip clicks
        if button == MouseButton::Left {
            if self.chrome_layout.win_min_btn.contains(x, y) {
                window.minimize();
                return;
            }
            if self.chrome_layout.win_max_btn.contains(x, y) {
                window.toggle_maximize();
                self.needs_redraw = true;
                return;
            }
            if self.chrome_layout.win_close_btn.contains(x, y) {
                self.shutdown();
                return;
            }
        }
        let tab_hit = self
            .chrome_layout
            .tab_rects
            .iter()
            .find(|(_, tr, _)| tr.contains(x, y))
            .map(|(idx, _, cr)| (*idx, *cr));
        if let Some((idx, cr)) = tab_hit {
            if cr.contains(x, y) && button == MouseButton::Left {
                self.close_tab(idx);
                window.set_title(&self.window_title());
                return;
            }
            if button == MouseButton::Middle {
                self.close_tab(idx);
                window.set_title(&self.window_title());
            } else if button == MouseButton::Left {
                self.active_tab = idx;
                self.refresh_after_tab_switch();
                window.set_title(&self.window_title());
                self.needs_redraw = true;
            }
            return;
        }
        if self.chrome_layout.new_tab_btn.contains(x, y) && button == MouseButton::Left {
            self.open_home_tab();
            window.set_title(&self.window_title());
            return;
        }

        if button != MouseButton::Left && !self.chrome_layout.webpage_viewport.contains(x, y) {
            return;
        }

        // 5. Toolbar buttons & Omnibox
        let cl = &self.chrome_layout;
        if cl.back_btn.contains(x, y) {
            if self.tabs[self.active_tab].can_go_back() {
                self.tabs[self.active_tab].go_back(&mut self.storage);
                self.focus = ActiveFocus::Page;
                self.sync_omnibox_from_active_tab();
                window.set_title(&self.window_title());
                self.needs_redraw = true;
            }
            return;
        }
        if cl.fwd_btn.contains(x, y) {
            if self.tabs[self.active_tab].can_go_forward() {
                self.tabs[self.active_tab].go_forward(&mut self.storage);
                self.focus = ActiveFocus::Page;
                self.sync_omnibox_from_active_tab();
                window.set_title(&self.window_title());
                self.needs_redraw = true;
            }
            return;
        }
        if cl.reload_btn.contains(x, y) {
            if mods.shift || self.cur_tab().is_loading() {
                if self.cur_tab().is_loading() {
                    self.cur_tab_mut().stop_loading();
                } else {
                    self.tabs[self.active_tab].reload_bypass_cache(&mut self.storage);
                }
            } else {
                self.tabs[self.active_tab].reload(&mut self.storage);
            }
            self.needs_redraw = true;
            return;
        }
        if cl.home_btn.contains(x, y) {
            let home = self.storage.settings.home().to_string();
            self.navigate_active_from_string(&home, window);
            return;
        }
        if cl.lock_btn.contains(x, y) {
            self.toggle_site_info();
            return;
        }
        if cl.star_btn.contains(x, y) {
            let title = self.cur_tab().title.clone();
            let url = self.cur_tab().url.to_string();
            self.storage.toggle_bookmark(&title, &url);
            if url == "about:bookmarks" || url == "about:home" {
                self.tabs[self.active_tab].reload(&mut self.storage);
            }
            self.needs_redraw = true;
            return;
        }
        if cl.omnibox_rect.contains(x, y) {
            let was_focused = self.focus == ActiveFocus::Omnibox;
            self.focus = ActiveFocus::Omnibox;
            if !was_focused {
                self.omnibox.select_all();
            } else {
                let ob = cl.omnibox_rect;
                self.omnibox.set_cursor_from_x(
                    x - (ob.x + 30.0),
                    &mut self.fonts,
                    crate::assets::FONT_UI,
                    crate::ui::ADDRESS_FONT_SIZE,
                    mods.shift,
                );
                self.dragging_omnibox = true;
            }
            self.suggestions.clear();
            self.needs_redraw = true;
            return;
        }
        if cl.zoom_out_btn.contains(x, y) {
            let z = self.cur_tab().zoom;
            self.cur_tab_mut().set_zoom(z - 0.1);
            self.needs_redraw = true;
            return;
        }
        if cl.zoom_reset_btn.contains(x, y) {
            self.cur_tab_mut().set_zoom(1.0);
            self.needs_redraw = true;
            return;
        }
        if cl.zoom_in_btn.contains(x, y) {
            let z = self.cur_tab().zoom;
            self.cur_tab_mut().set_zoom(z + 0.1);
            self.needs_redraw = true;
            return;
        }
        if cl.find_btn.contains(x, y) {
            self.show_find = !self.show_find;
            if self.show_find {
                self.focus = ActiveFocus::FindBar;
                self.find_input.select_all();
                let query = self.find_input.text.clone();
                self.cur_tab_mut().update_find_query(&query);
            } else {
                self.focus = ActiveFocus::Page;
                self.cur_tab_mut().reset_find();
            }
            self.needs_redraw = true;
            return;
        }
        if cl.theme_btn.contains(x, y) {
            self.toggle_theme(window);
            return;
        }
        if cl.devtools_btn.contains(x, y) {
            self.toggle_devtools();
            self.needs_redraw = true;
            return;
        }

        // 6. Bookmarks Bar clicks
        let bm_hit = self
            .chrome_layout
            .bookmark_chips
            .iter()
            .find(|(r, _)| r.contains(x, y))
            .map(|(_, u)| u.clone());
        if let Some(bm_url) = bm_hit {
            self.navigate_active_from_string(&bm_url, window);
            return;
        }

        // 7. Inline Password Save / Autofill bar & Floating Find Bar clicks
        if (self.pending_password_prompt.is_some() || self.autofill_suggestion.is_some())
            && self.chrome_layout.autofill_bar_rect.contains(x, y)
        {
            if self.chrome_layout.autofill_accept_btn.contains(x, y) {
                if self.pending_password_prompt.is_some() {
                    let _ = self.accept_password_prompt();
                } else if let Some((_, username)) = self.autofill_suggestion.take() {
                    let storage = &self.storage;
                    let idx = self.active_tab;
                    self.tabs[idx].autofill_saved_credentials(storage, Some(&username));
                }
            } else if self.chrome_layout.autofill_dismiss_btn.contains(x, y) {
                if self.pending_password_prompt.is_some() {
                    self.dismiss_password_prompt();
                } else {
                    self.autofill_suggestion = None;
                }
            }
            self.top_chrome_dirty = true;
            self.needs_redraw = true;
            return;
        }
        if self.show_find && self.chrome_layout.find_box_rect.contains(x, y) {
            if self.chrome_layout.find_prev_btn.contains(x, y) {
                self.cur_tab_mut().step_find_match(false);
            } else if self.chrome_layout.find_next_btn.contains(x, y) {
                self.cur_tab_mut().step_find_match(true);
            } else if self.chrome_layout.find_close_btn.contains(x, y) {
                self.show_find = false;
                self.focus = ActiveFocus::Page;
                self.cur_tab_mut().reset_find();
            } else {
                self.focus = ActiveFocus::FindBar;
            }
            self.needs_redraw = true;
            return;
        }

        // 8. Scrollbar dragging
        if self.chrome_layout.scrollbar_track.contains(x, y) {
            let thumb = self.chrome_layout.scrollbar_thumb;
            if thumb.contains(x, y) {
                self.dragging_scrollbar = Some(y - thumb.y);
            } else {
                let track = self.chrome_layout.scrollbar_track;
                let frac = ((y - track.y) / track.height.max(1.0)).clamp(0.0, 1.0);
                let max_sy = self.cur_tab().max_scroll_y();
                let target_sy = if frac >= 0.9999 {
                    max_sy
                } else if frac <= 0.0001 {
                    0.0
                } else {
                    (frac * max_sy).round().clamp(0.0, max_sy)
                };
                self.cur_tab_mut().set_scroll_position(target_sy);
                self.dragging_scrollbar = Some(thumb.height * 0.5);
            }
            self.needs_redraw = true;
            return;
        }

        // 9. DevTools clicks
        if self.show_devtools && self.chrome_layout.devtools_rect.contains(x, y) {
            for (i, kind) in [
                DevToolsTab::Elements,
                DevToolsTab::Console,
                DevToolsTab::Network,
                DevToolsTab::Performance,
                DevToolsTab::Sources,
                DevToolsTab::Application,
                DevToolsTab::Accessibility,
            ]
            .into_iter()
            .enumerate()
            {
                if self.chrome_layout.devtools_tab_btns[i].contains(x, y) {
                    self.cancel_console_drags();
                    self.devtools_tab = kind;
                    if kind != DevToolsTab::Console
                        && matches!(
                            self.focus,
                            ActiveFocus::ConsoleRepl | ActiveFocus::ConsoleOutput
                        )
                    {
                        self.focus = ActiveFocus::Page;
                    }
                    if kind == DevToolsTab::Console {
                        self.focus = ActiveFocus::ConsoleRepl;
                        self.sync_console_view();
                    }
                    self.notify_active_devtools_panel();
                    self.top_chrome_dirty = true;
                    self.needs_redraw = true;
                    return;
                }
            }
            if self.devtools_tab == DevToolsTab::Network {
                let nh = &self.chrome_layout.devtools_network_hits;
                if nh.clear_btn.contains(x, y) {
                    let tab_id = self.cur_tab().id;
                    self.cur_tab_mut().clear_net_log();
                    let v = self.devtools_network.get_or_default_mut(tab_id);
                    v.scroll = 0;
                    v.pinned_id = None;
                    self.notify_active_devtools_panel();
                    self.top_chrome_dirty = true;
                    self.needs_redraw = true;
                    return;
                }
                if nh.preserve_btn.contains(x, y) {
                    let next = !self.cur_tab().preserve_net_log();
                    self.cur_tab_mut().set_preserve_net_log(next);
                    self.top_chrome_dirty = true;
                    self.needs_redraw = true;
                    return;
                }
                for (r, flt) in nh.filter_btns {
                    if r.contains(x, y) {
                        let tab_id = self.cur_tab().id;
                        let v = self.devtools_network.get_or_default_mut(tab_id);
                        if v.filter != flt {
                            v.filter = flt;
                            v.scroll = 0;
                        }
                        self.top_chrome_dirty = true;
                        self.needs_redraw = true;
                        return;
                    }
                }
                if let Some(&(_, entry_id)) = nh.row_hits.iter().find(|(r, _)| r.contains(x, y)) {
                    let tab_id = self.cur_tab().id;
                    let v = self.devtools_network.get_or_default_mut(tab_id);
                    v.pinned_id = if v.pinned_id == Some(entry_id) {
                        None
                    } else {
                        Some(entry_id)
                    };
                    self.top_chrome_dirty = true;
                    self.needs_redraw = true;
                    return;
                }
                return;
            }
            if self.devtools_tab == DevToolsTab::Performance {
                if self.chrome_layout.devtools_perf_hits.clear_btn.contains(x, y) {
                    self.cur_tab_mut().clear_perf_log();
                    self.perf_state.clear();
                    self.notify_active_devtools_panel();
                    self.top_chrome_dirty = true;
                    self.needs_redraw = true;
                }
                return;
            }
            if self.devtools_tab == DevToolsTab::Sources {
                let sh = &self.chrome_layout.devtools_sources_hits;
                let cmd = if sh.pause_btn.contains(x, y) {
                    Some(0u8)
                } else if sh.resume_btn.contains(x, y) {
                    Some(1u8)
                } else if sh.step_over_btn.contains(x, y) {
                    Some(2u8)
                } else if sh.step_into_btn.contains(x, y) {
                    Some(3u8)
                } else if sh.step_out_btn.contains(x, y) {
                    Some(4u8)
                } else {
                    None
                };
                if let Some(c) = cmd {
                    self.cur_tab_mut().debug_command(c);
                    self.notify_active_devtools_panel();
                    self.top_chrome_dirty = true;
                    self.needs_redraw = true;
                    return;
                }
                if let Some((_, url)) = sh.source_rows.iter().find(|(r, _)| r.contains(x, y)).cloned() {
                    let tab_id = self.cur_tab().id;
                    let v = self.devtools_sources.get_or_default_mut(tab_id);
                    v.selected_url = Some(url);
                    v.scroll = 0;
                    self.top_chrome_dirty = true;
                    self.needs_redraw = true;
                    return;
                }
                if let Some((_, url, line)) = sh.line_rows.iter().find(|(r, _, _)| r.contains(x, y)).cloned() {
                    self.cur_tab_mut().debug_toggle_breakpoint(&url, line);
                    self.notify_active_devtools_panel();
                    self.top_chrome_dirty = true;
                    self.needs_redraw = true;
                    return;
                }
                return;
            }
            if self.devtools_tab == DevToolsTab::Application
                || self.devtools_tab == DevToolsTab::Accessibility
            {
                return;
            }
            if self.devtools_tab == DevToolsTab::Console {
                self.sync_console_view();
                if self.chrome_layout.devtools_console_copy_btn.contains(x, y) {
                    self.copy_console_selection();
                    self.needs_redraw = true;
                    return;
                }
                if self
                    .chrome_layout
                    .devtools_console_copy_all_btn
                    .contains(x, y)
                {
                    self.copy_console_all();
                    self.needs_redraw = true;
                    return;
                }
                if self.chrome_layout.devtools_console_clear_btn.contains(x, y) {
                    self.clear_console_view();
                    return;
                }
                if self
                    .chrome_layout
                    .devtools_console_scrollbar_track
                    .contains(x, y)
                {
                    self.focus = ActiveFocus::ConsoleOutput;
                    let thumb = self.chrome_layout.devtools_console_scrollbar_thumb;
                    let track = self.chrome_layout.devtools_console_scrollbar_track;
                    if thumb.height > 0.0 && thumb.contains(x, y) {
                        self.dragging_console_scrollbar = Some(y - thumb.y);
                    } else if thumb.height > 0.0 {
                        let avail = (track.height - thumb.height).max(1.0);
                        let frac = ((y - track.y - thumb.height * 0.5) / avail).clamp(0.0, 1.0);
                        let vp_h = self.chrome_layout.devtools_console_rect.height;
                        let tab_id = self.cur_tab().id;
                        self.devtools_console
                            .get_or_default_mut(tab_id)
                            .set_scroll_fraction(frac, vp_h);
                        self.dragging_console_scrollbar = Some(thumb.height * 0.5);
                    }
                    self.needs_redraw = true;
                    return;
                }
                if self.chrome_layout.devtools_console_rect.contains(x, y) {
                    self.focus = ActiveFocus::ConsoleOutput;
                    let vp = self.chrome_layout.devtools_console_rect;
                    let tab_id = self.cur_tab().id;
                    self.devtools_console
                        .get_or_default_mut(tab_id)
                        .mouse_down(vp, x, y, mods.shift, &mut self.fonts);
                    self.needs_redraw = true;
                    return;
                }
                if self.chrome_layout.devtools_repl_rect.contains(x, y) {
                    self.focus = ActiveFocus::ConsoleRepl;
                    let rr = self.chrome_layout.devtools_repl_rect;
                    self.repl_input.set_cursor_from_x(
                        x - (rr.x + 20.0),
                        &mut self.fonts,
                        crate::assets::FONT_UI,
                        12.5,
                        mods.shift,
                    );
                    self.dragging_repl = true;
                    self.needs_redraw = true;
                    return;
                }
            }
            return;
        }

        // 10. Webpage Viewport clicks
        let vp = self.chrome_layout.webpage_viewport;
        if vp.contains(x, y) {
            self.focus = ActiveFocus::Page;
            self.suggestions.clear();
            self.sync_omnibox_from_active_tab();
            if button == MouseButton::Right {
                self.begin_page_menu();
            }
            let bit = match button {
                MouseButton::Left => 1,
                MouseButton::Right => 2,
                MouseButton::Middle => 4,
            };
            self.page_pressed_buttons |= bit;
            self.tabs[self.active_tab].handle_mouse_down(vp, button, x, y, mods, &mut self.fonts);
            self.needs_redraw = true;
        }
    }

    fn open_tab_context_menu(&mut self, index: usize, x: f32, y: f32) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        let mut items = vec![
            (
                if tab.pinned {
                    String::from("Unpin tab")
                } else {
                    String::from("Pin tab")
                },
                ContextMenuAction::TabPin(index),
            ),
            (
                if tab.muted {
                    String::from("Unmute tab")
                } else {
                    String::from("Mute tab")
                },
                ContextMenuAction::TabMute(index),
            ),
            (
                String::from("Duplicate tab"),
                ContextMenuAction::TabDuplicate(index),
            ),
        ];
        if tab.group_id.is_some() {
            items.push((
                String::from("Remove from group"),
                ContextMenuAction::TabRemoveFromGroup(index),
            ));
        } else {
            items.push((
                String::from("Add tab to new group"),
                ContextMenuAction::TabNewGroup(index),
            ));
        }
        items.push((String::from("Close tab"), ContextMenuAction::TabClose(index)));
        if self.tabs.len() > 1 {
            items.push((
                String::from("Close other tabs"),
                ContextMenuAction::TabCloseOthers(index),
            ));
        }
        self.context_menu = Some(ContextMenu {
            x,
            y,
            items,
            page: None,
            selected: None,
            hints: Vec::new(),
            scroll: 0,
        });
        self.chrome_layout.context_menu_rows.clear();
        self.chrome_layout.context_menu_indices.clear();
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
    }

    fn open_context_menu(&mut self, x: f32, y: f32, target: Option<crate::tab::ContextReply>) {
        self.show_site_info = false;
        let s = self.storage.settings.language.strings();
        let mut items: Vec<(String, ContextMenuAction)> = Vec::new();
        let tab = self.cur_tab();
        let spell_node = target
            .as_ref()
            .and_then(|t| t.node.map(ferrum_html::NodeId));
        if let Some((nid, start, end, bad_word, suggestions)) =
            tab.spellcheck_context_at(spell_node)
        {
            for sug in suggestions {
                items.push((
                    sug.clone(),
                    ContextMenuAction::SpellReplace {
                        node: nid,
                        start,
                        end,
                        replacement: sug,
                    },
                ));
            }
            items.push((
                format!("Add \"{bad_word}\" to dictionary"),
                ContextMenuAction::SpellAddWord(bad_word),
            ));
        }
        // Use the release hit, including when no hover update has arrived.
        if let Some(link) = target.as_ref().and_then(|t| t.link.clone()) {
            items.push((
                s.ctx_open_link_new_tab.to_owned(),
                ContextMenuAction::OpenLinkNewTab(link.clone()),
            ));
            items.push((s.ctx_copy_link.to_owned(), ContextMenuAction::CopyLink(link)));
        }
        if tab.has_selection() {
            items.push((s.ctx_copy_selection.to_owned(), ContextMenuAction::CopySelection));
        }
        items.push((s.nav_back.to_owned(), ContextMenuAction::Back));
        items.push((s.nav_forward.to_owned(), ContextMenuAction::Forward));
        items.push((s.ctx_reload.to_owned(), ContextMenuAction::Reload));
        items.push((s.ctx_view_source.to_owned(), ContextMenuAction::ViewSource));
        if let Some(target) = target {
            let node = target.node.map(ferrum_html::NodeId);
            items.push((s.ctx_inspect_element.to_owned(), ContextMenuAction::InspectElement(node)));
        }

        self.context_menu = Some(ContextMenu {
            x, y, items, page: None, selected: None, hints: Vec::new(), scroll: 0,
        });
        self.chrome_layout.context_menu_rows.clear();
        self.chrome_layout.context_menu_indices.clear();
        self.top_chrome_dirty = true;
        self.needs_redraw = true;
    }

    fn run_context_menu_action(&mut self, act: ContextMenuAction, window: &mut PlatformWindow) {
        match act {
            ContextMenuAction::Browser(command) => self.run_browser_command(command, window),
            ContextMenuAction::Back => {
                if self.tabs[self.active_tab].can_go_back() {
                    self.tabs[self.active_tab].go_back(&mut self.storage);
                    self.sync_omnibox_from_active_tab();
                    window.set_title(&self.window_title());
                }
            }
            ContextMenuAction::Forward => {
                if self.tabs[self.active_tab].can_go_forward() {
                    self.tabs[self.active_tab].go_forward(&mut self.storage);
                    self.sync_omnibox_from_active_tab();
                    window.set_title(&self.window_title());
                }
            }
            ContextMenuAction::Reload => {
                self.tabs[self.active_tab].reload(&mut self.storage);
            }
            ContextMenuAction::OpenLinkNewTab(link) => {
                if let Ok(u) = self.cur_tab().resolve_base_url.join(&link)
                    && self.cur_tab().url.allows_navigation_to(&u)
                    && u.scheme != "javascript"
                {
                    self.open_new_tab(u, true);
                    window.set_title(&self.window_title());
                }
            }
            ContextMenuAction::CopyLink(link) => {
                Clipboard::set_text(&link);
            }
            ContextMenuAction::CopySelection => {
                self.cur_tab_mut().copy_selected_text();
            }
            ContextMenuAction::ConsoleCopySelection => {
                self.copy_console_selection();
            }
            ContextMenuAction::ConsoleCopyAll => {
                self.copy_console_all();
            }
            ContextMenuAction::ConsoleSelectAll => {
                self.sync_console_view();
                let tab_id = self.cur_tab().id;
                self.devtools_console
                    .get_or_default_mut(tab_id)
                    .select_all();
            }
            ContextMenuAction::ConsoleClear => {
                self.clear_console_view();
            }
            ContextMenuAction::ViewSource => {
                let cur = self.cur_tab().url.to_string();
                if !cur.starts_with("view-source:") {
                    if let Ok(u) = Url::parse(&format!("view-source:{cur}")) {
                        self.open_new_tab(u, true);
                        window.set_title(&self.window_title());
                    }
                }
            }
            ContextMenuAction::InspectElement(node) => {
                self.show_devtools = true;
                self.devtools_tab = DevToolsTab::Elements;
                self.sync_active_viewport();
                self.cur_tab_mut().inspect(node);
                self.notify_active_devtools_panel();
            }
            ContextMenuAction::SpellReplace {
                node,
                start,
                end,
                replacement,
            } => {
                self.cur_tab_mut()
                    .apply_spell_replacement(node, start, end, &replacement);
            }
            ContextMenuAction::SpellAddWord(word) => {
                self.storage.add_spell_word(&word);
                self.cur_tab_mut().needs_repaint = true;
            }
            ContextMenuAction::TabPin(idx) => {
                if let Some(tab) = self.tabs.get(idx) {
                    let next = !tab.pinned;
                    self.pin_tab(idx, next);
                }
            }
            ContextMenuAction::TabMute(idx) => {
                self.toggle_mute_tab(idx);
            }
            ContextMenuAction::TabDuplicate(idx) => {
                self.duplicate_tab(idx);
                window.set_title(&self.window_title());
            }
            ContextMenuAction::TabNewGroup(idx) => {
                let n = self.tab_groups.len();
                let color = crate::tabs_meta::TabGroupColor::ALL
                    [n % crate::tabs_meta::TabGroupColor::ALL.len()];
                self.create_tab_group(&format!("Group {}", n + 1), color, &[idx]);
            }
            ContextMenuAction::TabRemoveFromGroup(idx) => {
                self.remove_tab_from_group(idx);
            }
            ContextMenuAction::TabClose(idx) => {
                self.close_tab(idx);
                window.set_title(&self.window_title());
            }
            ContextMenuAction::TabCloseOthers(keep) => {
                if keep < self.tabs.len() {
                    let keep_id = self.tabs[keep].id;
                    let mut i = self.tabs.len();
                    while i > 0 {
                        i -= 1;
                        if self.tabs[i].id != keep_id && !self.tabs[i].pinned {
                            self.close_tab(i);
                        }
                    }
                    window.set_title(&self.window_title());
                }
            }
        }
        self.needs_redraw = true;
    }

    fn handle_key_down(
        &mut self,
        key: Key,
        code: &str,
        key_code: u32,
        mods: Modifiers,
        repeat: bool,
        window: &mut PlatformWindow,
    ) {
        if self.fullscreen_key(window,key,mods,repeat) {return;}
        if !self.is_fullscreen() && self.consume_menu_key(key, mods, repeat, window) {
            if !self.menu_keys.contains(&key) { self.menu_keys.push(key); }
            return;
        }
        if key == Key::Escape {
            if self.show_site_info {
                self.show_site_info = false;
                self.needs_redraw = true;
                return;
            }
        }

        // Global Browser Shortcuts
        if mods.ctrl && !mods.alt {
            match key {
                Key::Char('n') if mods.shift => {
                    if !repeat {
                        self.launch_incognito_window();
                    }
                    return;
                }
                Key::Char('t') => {
                    if mods.shift {
                        if self.reopen_closed_tab() {
                            window.set_title(&self.window_title());
                        }
                    } else {
                        self.open_home_tab();
                        window.set_title(&self.window_title());
                    }
                    return;
                }
                Key::Char('b') if mods.shift => {
                    if !repeat {
                        self.run_browser_command(crate::ui::BrowserCommand::BookmarkBar, window);
                        self.context_menu = None;
                    }
                    return;
                }
                Key::Char('o') if mods.shift => {
                    if !repeat {
                        self.run_browser_command(crate::ui::BrowserCommand::Library("about:bookmarks"),window);
                    }
                    return;
                }
                Key::Char('h') => {
                    if let Ok(u) = Url::parse("about:history") {
                        self.open_new_tab(u, true);
                        window.set_title(&self.window_title());
                    }
                    return;
                }
                Key::Char('j') => {
                    if let Ok(u) = Url::parse("about:downloads") {
                        self.open_new_tab(u, true);
                        window.set_title(&self.window_title());
                    }
                    return;
                }
                Key::Char('i') if mods.shift => {
                    self.toggle_devtools();
                    self.needs_redraw = true;
                    return;
                }
                Key::Char('m') if mods.shift => {
                    if !repeat {
                        if self.show_devtools && self.devtools_tab == DevToolsTab::Performance {
                            self.toggle_devtools();
                        } else {
                            let was_open = self.show_devtools;
                            self.show_devtools = true;
                            self.devtools_tab = DevToolsTab::Performance;
                            if matches!(
                                self.focus,
                                ActiveFocus::ConsoleRepl | ActiveFocus::ConsoleOutput
                            ) {
                                self.focus = ActiveFocus::Page;
                            }
                            if !was_open {
                                self.sync_active_viewport();
                            }
                            self.notify_active_devtools_panel();
                            self.top_chrome_dirty = true;
                            self.needs_redraw = true;
                        }
                    }
                    return;
                }
                Key::Char('w') => {
                    self.close_tab(self.active_tab);
                    window.set_title(&self.window_title());
                    return;
                }
                Key::Tab => {
                    let n = self.tabs.len();
                    if n > 1 {
                        self.active_tab = if mods.shift {
                            (self.active_tab + n - 1) % n
                        } else {
                            (self.active_tab + 1) % n
                        };
                        self.refresh_after_tab_switch();
                        window.set_title(&self.window_title());
                        self.needs_redraw = true;
                    }
                    return;
                }
                Key::Char('l') => {
                    self.focus = ActiveFocus::Omnibox;
                    self.omnibox.select_all();
                    self.needs_redraw = true;
                    return;
                }
                Key::Char('r') => {
                    if mods.shift {
                        self.tabs[self.active_tab].reload_bypass_cache(&mut self.storage);
                    } else {
                        self.tabs[self.active_tab].reload(&mut self.storage);
                    }
                    self.needs_redraw = true;
                    return;
                }
                Key::Char('d') => {
                    let title = self.cur_tab().title.clone();
                    let url = self.cur_tab().url.to_string();
                    self.storage.toggle_bookmark(&title, &url);
                    self.needs_redraw = true;
                    return;
                }
                Key::Char('f') => {
                    self.show_find = true;
                    self.focus = ActiveFocus::FindBar;
                    self.find_input.select_all();
                    let query = self.find_input.text.clone();
                    self.cur_tab_mut().update_find_query(&query);
                    self.needs_redraw = true;
                    return;
                }
                Key::Char('u') => {
                    let cur = self.cur_tab().url.to_string();
                    if !cur.starts_with("view-source:") {
                        if let Ok(u) = Url::parse(&format!("view-source:{cur}")) {
                            self.open_new_tab(u, true);
                            window.set_title(&self.window_title());
                        }
                    }
                    return;
                }
                Key::Plus => {
                    let z = self.cur_tab().zoom;
                    self.cur_tab_mut().set_zoom(z + 0.1);
                    self.needs_redraw = true;
                    return;
                }
                Key::Minus => {
                    let z = self.cur_tab().zoom;
                    self.cur_tab_mut().set_zoom(z - 0.1);
                    self.needs_redraw = true;
                    return;
                }
                Key::Char('0') => {
                    self.cur_tab_mut().set_zoom(1.0);
                    self.needs_redraw = true;
                    return;
                }
                Key::Char(d @ '1'..='9') => {
                    let idx = (d as usize) - ('1' as usize);
                    if idx < self.tabs.len() {
                        self.active_tab = idx;
                        self.refresh_after_tab_switch();
                        window.set_title(&self.window_title());
                        self.needs_redraw = true;
                    }
                    return;
                }
                _ => {}
            }
        }

        if mods.alt && !mods.ctrl {
            match key {
                Key::Left => {
                    if self.tabs[self.active_tab].can_go_back() {
                        self.tabs[self.active_tab].go_back(&mut self.storage);
                        self.sync_omnibox_from_active_tab();
                        window.set_title(&self.window_title());
                        self.needs_redraw = true;
                    }
                    return;
                }
                Key::Right => {
                    if self.tabs[self.active_tab].can_go_forward() {
                        self.tabs[self.active_tab].go_forward(&mut self.storage);
                        self.sync_omnibox_from_active_tab();
                        window.set_title(&self.window_title());
                        self.needs_redraw = true;
                    }
                    return;
                }
                _ => {}
            }
        }

        match key {
            Key::F5 => {
                if mods.ctrl || mods.shift {
                    self.tabs[self.active_tab].reload_bypass_cache(&mut self.storage);
                } else {
                    self.tabs[self.active_tab].reload(&mut self.storage);
                }
                self.needs_redraw = true;
                return;
            }
            Key::F12 => {
                self.toggle_devtools();
                self.needs_redraw = true;
                return;
            }
            Key::F1 if !repeat && !mods.ctrl && !mods.alt && !mods.shift => {
                if let Ok(u) = Url::parse("about:help") {
                    self.open_new_tab(u, true);
                    window.set_title(&self.window_title());
                }
                return;
            }
            _ => {}
        }

        // Focused UI widget key handling
        match self.focus {
            ActiveFocus::Omnibox => match key {
                Key::Enter => {
                    let raw = if let Some(idx) = self.selected_suggestion
                        && let Some((_, u)) = self.suggestions.get(idx)
                    {
                        u.clone()
                    } else {
                        self.omnibox.text.clone()
                    };
                    self.navigate_active_from_string(&raw, window);
                }
                Key::Escape => {
                    self.focus = ActiveFocus::Page;
                    self.suggestions.clear();
                    self.sync_omnibox_from_active_tab();
                    self.needs_redraw = true;
                }
                Key::Down if !self.suggestions.is_empty() => {
                    let n = self.suggestions.len();
                    self.selected_suggestion = Some(match self.selected_suggestion {
                        Some(i) => (i + 1) % n,
                        None => 0,
                    });
                    self.needs_redraw = true;
                }
                Key::Up if !self.suggestions.is_empty() => {
                    let n = self.suggestions.len();
                    self.selected_suggestion = Some(match self.selected_suggestion {
                        Some(0) | None => n - 1,
                        Some(i) => i - 1,
                    });
                    self.needs_redraw = true;
                }
                _ => {
                    if self.omnibox.handle_key(key, mods) {
                        self.update_omnibox_suggestions();
                        self.needs_redraw = true;
                    }
                }
            },
            ActiveFocus::FindBar => match key {
                Key::Enter => {
                    self.cur_tab_mut().step_find_match(!mods.shift);
                    self.needs_redraw = true;
                }
                Key::Escape => {
                    self.show_find = false;
                    self.focus = ActiveFocus::Page;
                    self.cur_tab_mut().reset_find();
                    self.needs_redraw = true;
                }
                _ => {
                    if self.find_input.handle_key(key, mods) {
                        let q = self.find_input.text.clone();
                        self.cur_tab_mut().update_find_query(&q);
                        self.needs_redraw = true;
                    }
                }
            },
            ActiveFocus::ConsoleRepl => match key {
                Key::Enter => {
                    let cmd = self.repl_input.text.trim().to_owned();
                    if !cmd.is_empty() {
                        self.repl_input.set_text("");
                        let tab_id = self.cur_tab().id;
                        self.devtools_console
                            .get_or_default_mut(tab_id)
                            .pinned_to_bottom = true;
                        self.cur_tab_mut().eval_console_repl(&cmd);
                        self.needs_redraw = true;
                    }
                }
                Key::Escape => {
                    self.focus = ActiveFocus::Page;
                    self.needs_redraw = true;
                }
                Key::Char('c')
                    if mods.ctrl
                        && !mods.alt
                        && self.repl_input.selection_range().is_none()
                        && self
                            .active_console_view()
                            .is_some_and(|v| v.has_selection()) =>
                {
                    self.copy_console_selection();
                }
                _ => {
                    if self.repl_input.handle_key(key, mods) {
                        self.needs_redraw = true;
                    }
                }
            },
            ActiveFocus::ConsoleOutput => {
                if mods.ctrl && !mods.alt {
                    match key {
                        Key::Char('c') => {
                            self.copy_console_selection();
                        }
                        Key::Char('a') => {
                            self.sync_console_view();
                            let tab_id = self.cur_tab().id;
                            if self
                                .devtools_console
                                .get_or_default_mut(tab_id)
                                .select_all()
                            {
                                self.needs_redraw = true;
                            }
                        }
                        _ => {}
                    }
                } else if !mods.alt {
                    let vp_h = self.chrome_layout.devtools_console_rect.height;
                    let tab_id = self.cur_tab().id;
                    match key {
                        Key::Escape => {
                            if !self
                                .devtools_console
                                .get_or_default_mut(tab_id)
                                .clear_selection()
                            {
                                self.focus = ActiveFocus::Page;
                            }
                            self.needs_redraw = true;
                        }
                        Key::Up => {
                            self.sync_console_view();
                            if self
                                .devtools_console
                                .get_or_default_mut(tab_id)
                                .scroll_by(-34.0, vp_h)
                            {
                                self.needs_redraw = true;
                            }
                        }
                        Key::Down => {
                            self.sync_console_view();
                            if self
                                .devtools_console
                                .get_or_default_mut(tab_id)
                                .scroll_by(34.0, vp_h)
                            {
                                self.needs_redraw = true;
                            }
                        }
                        Key::PageUp => {
                            self.sync_console_view();
                            if self
                                .devtools_console
                                .get_or_default_mut(tab_id)
                                .scroll_by(-(vp_h * 0.85).max(34.0), vp_h)
                            {
                                self.needs_redraw = true;
                            }
                        }
                        Key::PageDown => {
                            self.sync_console_view();
                            if self
                                .devtools_console
                                .get_or_default_mut(tab_id)
                                .scroll_by((vp_h * 0.85).max(34.0), vp_h)
                            {
                                self.needs_redraw = true;
                            }
                        }
                        Key::Home => {
                            self.sync_console_view();
                            self.devtools_console
                                .get_or_default_mut(tab_id)
                                .scroll_to_top(vp_h);
                            self.needs_redraw = true;
                        }
                        Key::End => {
                            self.sync_console_view();
                            self.devtools_console
                                .get_or_default_mut(tab_id)
                                .scroll_to_bottom(vp_h);
                            self.needs_redraw = true;
                        }
                        _ => {}
                    }
                }
            }
            ActiveFocus::Page => {
                if key == Key::Escape && !repeat && self.cur_tab().is_loading() {
                    self.cur_tab_mut().stop_loading();
                    self.needs_redraw = true;
                } else if self.tabs[self.active_tab].handle_key_down(
                    key,
                    code,
                    key_code,
                    mods,
                    repeat,
                    &mut self.storage,
                ) {
                    self.sync_omnibox_from_active_tab();
                    window.set_title(&self.window_title());
                    self.needs_redraw = true;
                }
            }
        }
    }

    fn navigate_active_from_string(&mut self, raw: &str, window: &mut PlatformWindow) {
        let mut target = Url::from_user_input(raw, &self.storage.settings.search_template);
        // The address field is a navigation control. Never evaluate pasted
        // text with the privileges of the currently displayed document.
        if target.scheme == "javascript" {
            target = Url::parse("about:invalid-url").unwrap();
        }
        self.focus = ActiveFocus::Page;
        self.suggestions.clear();
        self.selected_suggestion = None;
        self.show_site_info = false;
        self.tabs[self.active_tab].navigate(target, true, &mut self.storage);
        self.sync_omnibox_from_active_tab();
        window.set_title(&self.window_title());
        self.needs_redraw = true;
    }

    pub(super) fn rect_to_pixel_box(
        r: ferrum_layout::Rect,
        win_w: u32,
        win_h: u32,
        pad: f32,
    ) -> Option<ferrum_platform::PixelBox> {
        if r.width <= 0.0 || r.height <= 0.0 || win_w == 0 || win_h == 0 {
            return None;
        }
        let x0 = ((r.x - pad).floor().max(0.0) as u32).min(win_w);
        let y0 = ((r.y - pad).floor().max(0.0) as u32).min(win_h);
        let x1 = ((r.right() + pad).ceil().max(0.0) as u32).min(win_w);
        let y1 = ((r.bottom() + pad).ceil().max(0.0) as u32).min(win_h);
        (x1 > x0 && y1 > y0).then(|| ferrum_platform::PixelBox {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        })
    }

    pub(super) fn intersect_pixel_box(
        a: ferrum_platform::PixelBox,
        b: ferrum_platform::PixelBox,
    ) -> Option<ferrum_platform::PixelBox> {
        let x0 = a.x.max(b.x);
        let y0 = a.y.max(b.y);
        let x1 = a.x.saturating_add(a.width).min(b.x.saturating_add(b.width));
        let y1 = a.y.saturating_add(a.height).min(b.y.saturating_add(b.height));
        (x1 > x0 && y1 > y0).then(|| ferrum_platform::PixelBox {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        })
    }

    pub(super) fn restore_vp_underlays(
        &mut self,
        restored_boxes: &mut Vec<ferrum_platform::PixelBox>,
    ) {
        let stride = self.painter.width as usize;
        let max_h = self.painter.height as usize;
        while let Some((b, pixels)) = self.vp_underlays.pop() {
            let (bx, by, bw, bh) = (b.x as usize, b.y as usize, b.width as usize, b.height as usize);
            if bw == 0
                || bh == 0
                || bx.saturating_add(bw) > stride
                || by.saturating_add(bh) > max_h
                || pixels.len() != bw * bh
            {
                continue;
            }
            for row in 0..bh {
                let src_off = row * bw;
                let dst_off = (by + row) * stride + bx;
                self.painter.pixels[dst_off..dst_off + bw]
                    .copy_from_slice(&pixels[src_off..src_off + bw]);
            }
            restored_boxes.push(b);
        }
    }

    pub(super) fn save_vp_underlay(
        &mut self,
        vp_box: ferrum_platform::PixelBox,
        overlay: ferrum_platform::PixelBox,
    ) {
        let Some(b) = Self::intersect_pixel_box(vp_box, overlay) else {
            return;
        };
        let stride = self.painter.width as usize;
        let (bx, by, bw, bh) = (b.x as usize, b.y as usize, b.width as usize, b.height as usize);
        if bw == 0
            || bh == 0
            || bx.saturating_add(bw) > stride
            || by.saturating_add(bh) > self.painter.height as usize
        {
            return;
        }
        let mut snap = Vec::with_capacity(bw * bh);
        for row in 0..bh {
            let s = (by + row) * stride + bx;
            snap.extend_from_slice(&self.painter.pixels[s..s + bw]);
        }
        self.vp_underlays.push((b, snap));
    }

    pub(super) fn preserve_presented_viewport_before_change(
        &mut self,
        keep_target: Option<(u32, u64, (u32, u32, u32, u32))>,
    ) {
        let Some((tid, ngen, vp_px, seq)) = self.presented_vp_state else {
            self.vp_underlays.clear();
            return;
        };
        if Some((tid, ngen, vp_px)) == keep_target {
            return;
        }
        let mut dummy = Vec::new();
        self.restore_vp_underlays(&mut dummy);
        if let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|t| t.id == tid && t.nav_generation == ngen)
        {
            tab.preserve_presented_viewport(&self.painter, vp_px, seq);
        }
        self.presented_vp_state = None;
    }

    fn append_restored_overlay_damage(
        restored: &[ferrum_platform::PixelBox],
        gpu_shift: Option<ferrum_platform::GpuScrollShift>,
        dirty_boxes: &mut Vec<ferrum_platform::PixelBox>,
    ) {
        for &rb in restored {
            if let Some(sh) = gpu_shift
                && sh.dy != 0
            {
                if let Some(inside) = Self::intersect_pixel_box(rb, sh.rect) {
                    let sy0 = (inside.y as i32 - sh.dy)
                        .clamp(sh.rect.y as i32, (sh.rect.y + sh.rect.height) as i32)
                        as u32;
                    let sy1 = ((inside.y + inside.height) as i32 - sh.dy)
                        .clamp(sh.rect.y as i32, (sh.rect.y + sh.rect.height) as i32)
                        as u32;
                    if sy1 > sy0 {
                        dirty_boxes.push(ferrum_platform::PixelBox {
                            x: inside.x,
                            y: sy0,
                            width: inside.width,
                            height: sy1 - sy0,
                        });
                    }
                    if inside != rb {
                        dirty_boxes.push(rb);
                    }
                } else {
                    dirty_boxes.push(rb);
                }
            } else {
                dirty_boxes.push(rb);
            }
        }
    }

    pub fn render_and_present(&mut self, window: &mut PlatformWindow) {
        if !self.window_visible || self.should_quit {
            self.needs_redraw = false;
            return;
        }
        self.sync_fullscreen(window);
        self.check_panel();
        let (win_w, win_h) = window.size();
        if (win_w, win_h) != (self.painter.width, self.painter.height) {
            self.preserve_presented_viewport_before_change(None);
        }
        self.painter.resize(win_w, win_h);
        if self.is_fullscreen() {
            self.top_chrome_dirty = true;
            self.paint_fullscreen(window);
            let nav_flags = u8::from(self.tabs[self.active_tab].can_go_back())
                | (u8::from(self.tabs[self.active_tab].can_go_forward()) << 1);
            self.last_present_sig = Some((
                win_w,
                win_h,
                self.tabs[self.active_tab].id,
                self.tabs[self.active_tab].nav_generation,
                self.tabs[self.active_tab].zoom.to_bits(),
                self.tabs.len(),
                nav_flags,
            ));
            return;
        }

        self.chrome_layout = ChromeLayout::compute(
            win_w as f32,
            win_h as f32,
            self.tabs.len(),
            self.active_tab,
            &self.storage.bookmarks,
            self.storage.settings.show_bookmark_bar,
            if self.focus == ActiveFocus::Omnibox {
                &self.suggestions
            } else {
                &[]
            },
            self.show_find,
            self.show_devtools,
            self.show_site_info,
            self.context_menu.as_ref(),
            &mut self.fonts,
        ).for_page(&self.tabs[self.active_tab]);
        self.chrome_layout.apply_tab_extras(
            &self.tabs,
            self.active_tab,
            &self.tab_groups,
            self.storage.incognito,
            &mut self.fonts,
        );
        if self.storage.settings.vertical_tabs {
            self.chrome_layout.apply_vertical_tabs(
                win_w as f32,
                win_h as f32,
                self.storage.settings.show_bookmark_bar,
                &self.tabs,
                &self.tab_groups,
            );
        }
        self.sync_console_view();

        window.set_caption_drag_region(
            self.chrome_layout.caption_drag_x0,
            self.chrome_layout.caption_drag_x1,
            crate::ui::TAB_BAR_H,
        );

        let vp = self.chrome_layout.webpage_viewport;
        let vp_x = vp.x.round().max(0.0) as u32;
        let vp_y = vp.y.round().max(0.0) as u32;
        let vp_w = vp.width.round().max(1.0) as u32;
        let vp_h = vp.height.round().max(1.0) as u32;
        let vp_tuple = (vp_x, vp_y, vp_w, vp_h);
        let vp_box = ferrum_platform::PixelBox {
            x: vp_x,
            y: vp_y,
            width: vp_w,
            height: vp_h,
        };
        let active_id = self.tabs[self.active_tab].id;
        let active_gen = self.tabs[self.active_tab].nav_generation;
        self.preserve_presented_viewport_before_change(Some((active_id, active_gen, vp_tuple)));
        let mut restored_overlay_boxes = Vec::new();
        self.restore_vp_underlays(&mut restored_overlay_boxes);
        let cached_vp_seq = self.presented_vp_state.and_then(|(tid, ngen, vpt, seq)| {
            (tid == active_id && ngen == active_gen && vpt == vp_tuple).then_some(seq)
        });

        let caret_on = self.caret_is_visible();
        let nav_flags = u8::from(self.tabs[self.active_tab].can_go_back())
            | (u8::from(self.tabs[self.active_tab].can_go_forward()) << 1);
        let cur_sig = (
            win_w,
            win_h,
            active_id,
            active_gen,
            self.tabs[self.active_tab].zoom.to_bits(),
            self.tabs.len(),
            nav_flags,
        );
        let scrollbar_hovered = self
            .chrome_layout
            .scrollbar_thumb
            .contains(self.mouse_pos.0, self.mouse_pos.1);
        let cur_scrollbar = (
            self.tabs[self.active_tab].scroll_y.to_bits(),
            self.tabs[self.active_tab].page_height().map(f32::to_bits),
            scrollbar_hovered,
        );
        let scrollbar_dirty = cur_scrollbar != self.last_present_scrollbar;
        let sb_track = self.chrome_layout.scrollbar_track;
        let overlay_scrollbar = sb_track.width > 0.0 && sb_track.x < vp.right();
        let top_tooltip_possible = self.mouse_pos.0 >= 0.0
            && (0.0..=vp.y + 4.0).contains(&self.mouse_pos.1)
            && crate::ui::is_hovering_top_tooltip_control(&self.chrome_layout, self.mouse_pos);
        let chrome_t0 = Instant::now();
        if self.show_devtools {
            let _ = self.tabs[self.active_tab].process_memory_bytes();
        }
        let floating_popup = self.show_find
            || self.show_site_info
            || self.context_menu.is_some()
            || (self.focus == ActiveFocus::Omnibox
                && !self.chrome_layout.suggestion_rows.is_empty())
            || top_tooltip_possible;
        let floating_or_panel = floating_popup
            || self.show_devtools
            || crate::ui::has_active_ui_animation()
            || self.tabs[self.active_tab].is_loading();
        let can_reuse_chrome = !self.top_chrome_dirty
            && !floating_or_panel
            && self.last_present_sig == Some(cur_sig);

        let _ = self.tabs[self.active_tab].take_frame_dirty_rows();
        let _ = self.tabs[self.active_tab].take_video_overlay_dirty();

        let page_caret = caret_on
            && self.focus == ActiveFocus::Page
            && self.tabs[self.active_tab].interaction.focused.is_some();

        let dark = self.storage.settings.dark_mode;
        let lang = self.storage.settings.language;
        let pill_top = win_h.saturating_sub(32).max(vp_y);
        let pill_box = (win_h > pill_top && vp_w > 0).then_some(ferrum_platform::PixelBox {
            x: vp_x,
            y: pill_top,
            width: vp_w,
            height: win_h - pill_top,
        });
        let sb_box = Self::rect_to_pixel_box(sb_track, win_w, win_h, 0.0);

        let is_in_proc_tab = !self.tabs[self.active_tab].is_remote();
        let vp_t0 = is_in_proc_tab.then(Instant::now);
        let vp_damage = self.tabs[self.active_tab].paint_viewport_damage(
            &mut self.painter,
            &mut self.fonts,
            vp,
            page_caret,
            cached_vp_seq,
        );
        let in_proc_page_us = vp_t0
            .map(|t0| t0.elapsed().as_micros().min(u32::MAX as u128) as u32)
            .unwrap_or(0);
        self.tabs[self.active_tab].needs_repaint = false;
        self.presented_vp_state = vp_damage
            .new_seq
            .map(|seq| (active_id, active_gen, vp_tuple, seq));

        let (gpu_shift, dirty_boxes) = if can_reuse_chrome {
            let mut boxes = vp_damage.dirty_boxes;
            Self::append_restored_overlay_damage(&restored_overlay_boxes, vp_damage.gpu_shift, &mut boxes);

            if scrollbar_dirty || overlay_scrollbar {
                if overlay_scrollbar
                    && let Some(sbb) = sb_box
                {
                    self.save_vp_underlay(vp_box, sbb);
                }
                paint_scrollbar(
                    &mut self.painter,
                    &mut self.chrome_layout,
                    &self.tabs[self.active_tab],
                    self.mouse_pos,
                    dark,
                );
                if let Some(sbb) = sb_box
                    && !boxes.contains(&sbb)
                {
                    boxes.push(sbb);
                }
            }

            if self.tabs[self.active_tab].hovered_link.is_some() {
                if let Some(pb) = pill_box {
                    self.save_vp_underlay(vp_box, pb);
                    if !boxes.contains(&pb) {
                        boxes.push(pb);
                    }
                }
                paint_hovered_link_pill(
                    &mut self.painter,
                    &mut self.fonts,
                    &self.chrome_layout,
                    &self.tabs[self.active_tab],
                    dark,
                    lang,
                );
            }

            (vp_damage.gpu_shift, boxes)
        } else {
            // Save clean webpage underlays before `paint_browser_chrome` draws any floating
            // overlays over `vp` so future incremental scroll frames remain bit-exact!
            if overlay_scrollbar
                && let Some(sbb) = sb_box
            {
                self.save_vp_underlay(vp_box, sbb);
            }
            if self.tabs[self.active_tab].hovered_link.is_some()
                && let Some(pb) = pill_box
            {
                self.save_vp_underlay(vp_box, pb);
            }
            if self.show_find
                && let Some(fb) =
                    Self::rect_to_pixel_box(self.chrome_layout.find_box_rect, win_w, win_h, 40.0)
            {
                self.save_vp_underlay(vp_box, fb);
            }
            if self.focus == ActiveFocus::Omnibox && !self.chrome_layout.suggestion_rows.is_empty()
            {
                let first = self.chrome_layout.suggestion_rows[0].0;
                let total_h = (self.chrome_layout.suggestion_rows.len() as f32)
                    * crate::ui::SUGGESTION_ROW_H;
                let sug_rect = ferrum_layout::Rect {
                    x: first.x,
                    y: first.y,
                    width: first.width,
                    height: total_h,
                };
                if let Some(sb) = Self::rect_to_pixel_box(sug_rect, win_w, win_h, 52.0) {
                    self.save_vp_underlay(vp_box, sb);
                }
            }
            if self.show_site_info
                && let Some(sib) =
                    Self::rect_to_pixel_box(self.chrome_layout.site_info_rect, win_w, win_h, 52.0)
            {
                self.save_vp_underlay(vp_box, sib);
            }
            if self.context_menu.is_some()
                && let Some(cmb) = Self::rect_to_pixel_box(
                    self.chrome_layout.context_menu_rect,
                    win_w,
                    win_h,
                    52.0,
                )
            {
                self.save_vp_underlay(vp_box, cmb);
            }
            if top_tooltip_possible && vp_h > 0 {
                self.save_vp_underlay(
                    vp_box,
                    ferrum_platform::PixelBox {
                        x: vp_x,
                        y: vp_y,
                        width: vp_w,
                        height: 60.min(vp_h),
                    },
                );
            }

            let anim_phase = self.start_time.elapsed().as_secs_f32();
            let is_maximized = window.is_maximized();
            let pw_label = self
                .pending_password_prompt
                .as_ref()
                .map(|p| format!("Save {} ({})?", p.origin, p.username));
            let af_label = if pw_label.is_none() {
                self.autofill_suggestion
                    .as_ref()
                    .map(|(_, u)| format!("Fill login {u}?"))
            } else {
                None
            };
            paint_browser_chrome(
                &mut self.painter,
                &mut self.fonts,
                &mut self.chrome_layout,
                ChromeRenderState {
                    tabs: &self.tabs,
                    active_tab: self.active_tab,
                    storage: &self.storage,
                    omnibox: &self.omnibox,
                    find_input: &self.find_input,
                    repl_input: &self.repl_input,
                    focus: self.focus,
                    suggestions: &self.suggestions,
                    selected_suggestion: self.selected_suggestion,
                    show_find: self.show_find,
                    show_devtools: self.show_devtools,
                    show_site_info: self.show_site_info,
                    panel: self.panel.as_ref(),
                    context_menu: self.context_menu.as_ref(),
                    tab_groups: &self.tab_groups,
                    devtools_tab: self.devtools_tab,
                    console_view: self.devtools_console.get(self.tabs[self.active_tab].id),
                    network_view: self.devtools_network.get(self.tabs[self.active_tab].id),
                    perf_state: Some(&self.perf_state),
                    sources_view: self.devtools_sources.get(self.tabs[self.active_tab].id),
                    app_view: self.devtools_app.get(self.tabs[self.active_tab].id),
                    a11y_view: self.devtools_a11y.get(self.tabs[self.active_tab].id),
                    password_prompt_label: pw_label.as_deref(),
                    autofill_prompt_label: af_label.as_deref(),
                    mouse_pos: self.mouse_pos,
                    anim_phase,
                    caret_visible: caret_on,
                    is_maximized,
                },
            );

            // When no floating popup overlaps `vp` and the window signature matches
            // (e.g. progressive loading bar or docked DevTools open while scrolling),
            // preserve GPU `CopySubresourceRegion` on `vp` and upload ONLY top chrome,
            // right side (scrollbar + docked DevTools), and the newly exposed page strips!
            if !floating_popup && self.last_present_sig == Some(cur_sig) {
                let mut boxes = vp_damage.dirty_boxes;
                Self::append_restored_overlay_damage(
                    &restored_overlay_boxes,
                    vp_damage.gpu_shift,
                    &mut boxes,
                );
                if vp_y > 0 && win_w > 0 {
                    boxes.push(ferrum_platform::PixelBox {
                        x: 0,
                        y: 0,
                        width: win_w,
                        height: vp_y,
                    });
                }
                let right_x = vp_x.saturating_add(vp_w);
                if right_x < win_w && win_h > vp_y {
                    boxes.push(ferrum_platform::PixelBox {
                        x: right_x,
                        y: vp_y,
                        width: win_w - right_x,
                        height: win_h - vp_y,
                    });
                }
                if overlay_scrollbar
                    && let Some(sbb) = sb_box
                {
                    boxes.push(sbb);
                }
                if self.tabs[self.active_tab].hovered_link.is_some()
                    && let Some(pb) = pill_box
                {
                    boxes.push(pb);
                }
                (vp_damage.gpu_shift, boxes)
            } else {
                (
                    None,
                    vec![ferrum_platform::PixelBox {
                        x: 0,
                        y: 0,
                        width: win_w,
                        height: win_h,
                    }],
                )
            }
        };
        let ui_chrome_us = (chrome_t0.elapsed().as_micros().min(u32::MAX as u128) as u32)
            .saturating_sub(in_proc_page_us);
        let is_full_window_upload = gpu_shift.is_none()
            && dirty_boxes
                .iter()
                .any(|b| b.x == 0 && b.y == 0 && b.width == win_w && b.height == win_h);
        let present_mode = if can_reuse_chrome && !is_full_window_upload {
            crate::ui::perf::PresentMode::DirtyRows
        } else {
            crate::ui::perf::PresentMode::Full
        };

        let present_t0 = Instant::now();
        let video_overlay = self.tabs[self.active_tab].active_video_overlay(vp);
        window.present_damage(
            &self.painter.pixels,
            self.painter.width,
            self.painter.height,
            gpu_shift,
            &dirty_boxes,
            video_overlay,
        );
        let present_us = present_t0.elapsed().as_micros().min(u32::MAX as u128) as u32;
        self.tabs[self.active_tab].note_video_submission(window.submitted_video());
        let active_id = self.tabs[self.active_tab].id;
        let stages = self.tabs[self.active_tab].latest_stage_timings();
        self.perf_state.record_frame(
            Instant::now(),
            active_id,
            stages,
            ui_chrome_us,
            present_us,
            present_mode,
        );
        if let Some(panel) = &mut self.panel {
            panel.painted = true;
        }
        if let Some(a11y) = self.tabs[self.active_tab].a11y_snapshot((vp.x, vp.y)) {
            window.set_accessibility_tree(a11y);
        }
        self.last_present_sig = Some(cur_sig);
        self.last_present_scrollbar = cur_scrollbar;
        self.last_present_hovered_link = self.tabs[self.active_tab].hovered_link.clone();
        self.top_chrome_dirty = false;
        self.last_loading_redraw = Instant::now();
        self.needs_redraw = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource_cache;

    fn seed_image(scope: u64, url: &str) {
        let body = b"scope-image";
        let digest = resource_cache::content_digest(body);
        let image = ferrum_image::ImageResource::from(ferrum_image::RgbaImage::new(1, 1));
        resource_cache::store_image(
            scope,
            resource_cache::scope_generation(scope),
            url,
            resource_cache::variant_tag(&digest, body.len()),
            digest,
            body.len(),
            &image,
        );
    }

    #[test]
    fn reported_renderer_scopes_follow_tab_close_and_last_tab_cleanup() {
        let _guard = resource_cache::test_lock();
        // Avoid an internal home page with scripts on the last-tab path: this
        // test only checks scope ownership.
        let mut storage = BrowserStorage::in_memory();
        storage.settings.home_url = String::from("about:blank");
        let mut app = BrowserApp::with_profile(
            400,
            300,
            Some("about:blank"),
            storage,
            HttpClient::new(),
            false,
        );
        let profile = app.storage.resource_cache_scope();

        // A dropped scope reported earlier is released as soon as a newer
        // report replaces it.
        let removed = resource_cache::ephemeral_scope();
        seed_image(removed, "https://ephemeral.example/dropped.png");
        app.tabs[0].replace_worker_cache_scopes(vec![removed]);
        app.tabs[0].replace_worker_cache_scopes(Vec::new());
        assert_eq!(resource_cache::stats_for_scope(removed).entries, 0);

        // A renderer reports the scopes of its sandboxed descendant frames to
        // the UI shell. Closing a tab must release them once no surviving tab
        // references them, including on the last-tab path.
        app.open_new_tab(Url::parse("about:blank").unwrap(), false);
        assert_eq!(app.tabs.len(), 2);
        let scope = resource_cache::ephemeral_scope();
        app.tabs[0].replace_worker_cache_scopes(vec![scope]);
        app.tabs[1].replace_worker_cache_scopes(vec![scope]);
        seed_image(scope, "https://ephemeral.example/frame.png");
        seed_image(profile, "https://profile.example/page.png");
        assert_eq!(resource_cache::stats_for_scope(scope).entries, 1);

        // One tab still owns the scope: it survives the sibling's close.
        app.close_tab(1);
        assert_eq!(resource_cache::stats_for_scope(scope).entries, 1);

        // Closing the last tab releases its reported ephemeral scopes and the
        // profile scope.
        app.close_tab(0);
        assert_eq!(resource_cache::stats_for_scope(scope).entries, 0);
        assert_eq!(resource_cache::stats_for_scope(profile).entries, 0);
        resource_cache::clear_scope(scope);
        resource_cache::clear_scope(profile);
    }

    #[test]
    fn closing_threaded_tab_releases_reported_sandboxed_iframe_scope() {
        let _guard = resource_cache::test_lock();
        let html = "<!doctype html><body><iframe sandbox=\"\" srcdoc=\"<p>sand</p>\"></iframe></body>";
        let url = format!(
            "data:text/html;charset=utf-8,{}",
            ferrum_net::url::percent_encode_query(html).replace('+', "%20")
        );
        let mut window = ferrum_platform::PlatformWindow::new_headless(
            ferrum_platform::WindowConfig {
                width: 800,
                height: 600,
                ..Default::default()
            },
        );
        let mut app = BrowserApp::new_isolated_desktop(800, 600, Some(&url));
        let profile = app.storage.resource_cache_scope();
        let start = Instant::now();
        let ephemeral = loop {
            app.tick(&mut window);
            let mut scopes = Vec::new();
            app.tabs[0].collect_cache_scopes(&mut scopes);
            if let Some(scope) = scopes
                .iter()
                .copied()
                .find(|&scope| resource_cache::is_ephemeral_scope(scope))
            {
                break scope;
            }
            assert!(
                start.elapsed() < Duration::from_secs(15),
                "threaded renderer did not report its sandboxed iframe scope"
            );
            std::thread::sleep(Duration::from_millis(5));
        };
        seed_image(ephemeral, "https://ephemeral.example/frame.png");
        assert_eq!(resource_cache::stats_for_scope(ephemeral).entries, 1);
        // A second tab keeps the window open so closing tab 0 takes the
        // regular removal path; the shell has no renderer frame tree of its
        // own and must rely on the reported scope.
        app.open_new_tab(Url::parse("about:blank").unwrap(), false);
        assert_eq!(app.tabs.len(), 2);
        app.close_tab(0);
        assert_eq!(resource_cache::stats_for_scope(ephemeral).entries, 0);
        app.shutdown();
        resource_cache::clear_scope(ephemeral);
        resource_cache::clear_scope(profile);
    }
}
