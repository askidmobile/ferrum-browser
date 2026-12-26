//! Conservative page-cache eligibility and lifecycle hooks for the host.
//! A cached document keeps its whole JS realm: timers and animation deadlines
//! are frozen by shifting the runtime clock on resume, never by draining work
//! while the document is parked.
use crate::{JsRuntime, JsVal};
use std::time::Duration;

impl JsRuntime {
    /// True when the runtime owns no background resource that would keep
    /// running while its host Tab is parked in the back/forward cache.
    pub fn bfcache_eligible(&self) -> bool {
        if self.pending_navigation.is_some()
            || self.pending_form.is_some()
            || self.pending_reload
            || !self.pending_open_tabs.is_empty()
            || !self.pending_popup_ops.is_empty()
            || !self.popup_handles.is_empty()
            || !self.submitting.is_empty()
            || !self.form_data_stack.is_empty()
            || !self.pending_scripts.is_empty()
            || !self.written_scripts.is_empty()
            || !self.open_doc_buffers.is_empty()
            || self.history.has_pending()
            || !self.doc.media_elements.is_empty()
            || self.has_pending_async_work()
            || self.has_pending_iframe_nav()
            || self.has_pending_image_events()
            || self.has_pending_jobs()
            || self.frames.waiting > 0
            || self.pending_frame_count > 0
            || self.active_worker_count() > 0
            || self.has_live_realtime()
            || self.has_playing_media()
            || self.media.busy()
            || self.web_audio.busy()
            || self.video_codecs.busy()
            || self.channels.busy()
            || self.indexed.busy()
            || self.crypto_jobs.busy()
            || self.streams.consuming()
            || !self.reads.is_empty()
        {
            return false;
        }
        true
    }

    /// Freezes the runtime clock across a parked interval so timers, rAF,
    /// animations and performance deadlines resume with their remaining delay.
    pub fn bfcache_resume_clock(&mut self, paused: Duration) {
        if !paused.is_zero() {
            self.start_instant = self
                .start_instant
                .checked_add(paused)
                .unwrap_or(self.start_instant);
        }
    }

    /// Dispatches a window `pagehide`/`pageshow` event carrying `persisted`.
    pub fn bfcache_dispatch_page_event(&mut self, event_type: &str, persisted: bool) {
        let ev = crate::events::create(self, event_type, true);
        self.set_prop_raw(ev, "persisted", JsVal::Bool(persisted));
        self.set_prop_raw(ev, "bubbles", JsVal::Bool(true));
        self.set_prop_raw(ev, "cancelable", JsVal::Bool(false));
        crate::events::dispatch_dom(self, None, ev);
    }
}
