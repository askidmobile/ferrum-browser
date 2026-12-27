//! Browser navigation and same-document History API entries share a cursor.
//! A document group is assigned only on a real navigation. URL equality alone
//! cannot establish that two entries may reuse the same JavaScript realm.
#[cfg(windows)]
use super::worker::process::History;
use super::{BrowserStorage, HttpRequest, JsRuntime, Rc, Tab, Url, view};
use ferrum_js::{
    history::{MAX_ENTRIES, PendingTraversal},
    structured::Snapshot,
};
#[cfg(windows)]
use ferrum_platform::ipc::{Peer, Service};

pub(super) struct Entry {
    pub(super) document: u64,
    pub(super) state: Option<Rc<Snapshot>>,
    pub(super) scroll: Option<(f32, f32)>,
    blank_creator: Option<super::BlankCreator>,
    /// HTTP method of the request that created this document entry. POST and
    /// other non-GET documents are never admitted to the page cache.
    pub(super) method: String,
    /// Browsing-context name (`window.name`) recorded for this history entry.
    /// Kept in sync with `Tab.window_name` and the active document so the
    /// page-cache restore and the history record never disagree.
    pub(super) window_name: Option<String>,
}
impl Tab {
    #[cfg(windows)]
    pub(super) fn seed_document(
        &mut self,
        generation: u64,
        group: u64,
        count: usize,
        cursor: usize,
    ) {
        self.nav_generation = generation - 1;
        let placeholder = Url::parse("about:blank").unwrap();
        self.history.resize(count, placeholder);
        self.entries.resize_with(count, || Entry {
            document: 0,
            state: None,
            scroll: None,
            blank_creator: None,
            method: String::from("GET"),
            window_name: None,
        });
        self.history_idx = cursor;
        self.history[cursor] = self.url.clone();
        self.entries[cursor].document = group;
    }
    #[cfg(windows)]
    fn history_broker(&self) -> Option<&Peer> {
        if self.frames.context.is_some() {
            return None;
        }
        self.http.renderer.as_ref().map(|r| &r.peer)
    }
    #[cfg(windows)]
    fn restore_group(&mut self, url: &Url) {
        type Saved = (usize, u64, Url, Option<Vec<u8>>, Option<(f32, f32)>);
        let Some(peer) = self.history_broker() else {
            return;
        };
        let Ok(saved) = peer.request::<Vec<Saved>>(Service::History, &History::Commit(url.clone()))
        else {
            return;
        };
        let window_name = self.window_name.clone();
        for (i, document, address, raw, scroll) in saved {
            if i >= self.entries.len() || !address.same_origin(url) {
                continue;
            }
            let state = raw
                .and_then(|b| Snapshot::from_packet(&b, 4 * 1024 * 1024).ok())
                .map(Rc::new);
            self.history[i] = address;
            self.entries[i] = Entry {
                document,
                state,
                scroll,
                blank_creator: None,
                method: String::from("GET"),
                window_name: window_name.clone(),
            };
            if i == self.history_idx {
                self.restore_scroll = scroll;
            }
        }
    }

    pub(super) fn bind_history_request(&self, req: &mut HttpRequest, traversal: bool) {
        if self.frames.context.is_none()
            && let Some(e) = self.entries.get(self.history_idx)
        {
            req.bind_history(self.id, e.document, traversal);
        }
    }
    pub(super) fn save_history_scroll(&mut self) {
        #[cfg(windows)]
        if self.js.is_some()
            && let Some(peer) = self.history_broker()
        {
            let _ = peer.request::<bool>(
                Service::History,
                &History::Scroll(self.scroll_x / self.zoom, self.scroll_y / self.zoom),
            );
        }
        if let Some(entry) = self.entries.get_mut(self.history_idx) {
            entry.scroll = Some((self.scroll_x / self.zoom, self.scroll_y / self.zoom));
        }
    }
    fn write_entry(&mut self, url: Url, entry: Entry, replace: bool) {
        #[cfg(windows)]
        if self.js.is_some()
            && let Some(peer) = self.history_broker()
        {
            let packet = entry.state.as_ref().and_then(|s| s.to_packet().ok());
            let _ = peer.request::<bool>(
                Service::History,
                &History::Write(url.clone(), packet, replace),
            );
        }
        if replace && !self.history.is_empty() {
            self.history[self.history_idx] = url;
            self.entries[self.history_idx] = entry;
        } else {
            self.history.truncate(self.history_idx + 1);
            self.entries.truncate(self.history_idx + 1);
            self.history.push(url);
            self.entries.push(entry);
            if self.history.len() > MAX_ENTRIES {
                self.history.remove(0);
                self.entries.remove(0);
                self.bfcache.on_front_removed();
            }
            self.history_idx = self.history.len() - 1;
        }
        debug_assert_eq!(self.history.len(), self.entries.len());
        self.prune_bfcache_after_history_change();
    }
    fn prune_bfcache_after_history_change(&mut self) {
        let keep: Vec<u64> = self.entries.iter().map(|entry| entry.document).collect();
        let entry_count = self.entries.len();
        self.bfcache.retain_documents(&keep, entry_count);
    }
    pub(super) fn navigation_entry(&mut self, url: &Url, push: bool, from_history: bool) {
        let same = self.history.get(self.history_idx) == Some(url);
        let blank_creator = self.current_blank_creator();
        if from_history {
            let window_name = self.window_name.clone();
            if let Some(entry) = self.entries.get_mut(self.history_idx) {
                entry.window_name = window_name;
            }
            self.restore_scroll = self.entries.get(self.history_idx).and_then(|e| e.scroll);
            return;
        }
        if !push && same {
            // Reload / same-URL replacement creates a new document realm in
            // the current history entry. Move the entry to the new document
            // group so sibling pushState entries keep pointing at the old
            // group and are treated as cross-document history steps.
            let method = self.navigation_method.clone();
            let mut restore_scroll = None;
            let window_name = self.window_name.clone();
            if let Some(entry) = self.entries.get_mut(self.history_idx) {
                entry.document = self.nav_generation;
                entry.method = method;
                entry.window_name = window_name;
                if blank_creator.is_some() {
                    entry.blank_creator = blank_creator;
                }
                restore_scroll = entry.scroll;
            }
            self.restore_scroll = restore_scroll;
            self.prune_bfcache_after_history_change();
            return;
        }
        let entry = Entry {
            document: self.nav_generation,
            state: None,
            scroll: None,
            blank_creator,
            method: self.navigation_method.clone(),
            window_name: self.window_name.clone(),
        };
        self.restore_scroll = None;
        self.write_entry(url.clone(), entry, !push || same)
    }
    pub(super) fn redirect_entry(&mut self, url: &Url) {
        let mut redirected = false;
        if let Some(old) = self.history.get_mut(self.history_idx)
            && old != url
        {
            redirected = true;
            // Never carry state into a different origin on reload or traversal.
            if !old.same_origin(url) {
                self.entries[self.history_idx] = Entry {
                    document: self.nav_generation,
                    state: None,
                    scroll: None,
                    blank_creator: None,
                    method: self.navigation_method.clone(),
                    window_name: self.window_name.clone(),
                };
                self.restore_scroll = None;
            }
            *old = url.clone();
        }
        if redirected {
            let method = self.navigation_method.clone();
            if let Some(entry) = self.entries.get_mut(self.history_idx) {
                entry.method = method;
            }
            // A redirect replaces the document in place; it must never inherit
            // stale URL-keyed page-cache entries from either generation.
            let entry_document = self
                .entries
                .get(self.history_idx)
                .map_or(0, |entry| entry.document);
            if entry_document != 0 {
                self.discard_cached_document(entry_document);
            }
            if self.nav_generation != 0 {
                self.discard_cached_document(self.nav_generation);
            }
        }
        self.prune_bfcache_after_history_change();
        #[cfg(windows)]
        self.restore_group(url);
    }
    pub(super) fn initialize_history(&self, rt: &mut JsRuntime) {
        let state = self
            .entries
            .get(self.history_idx)
            .and_then(|e| e.state.as_deref());
        rt.init_history(self.entries.len(), self.history_idx, state);
    }
    pub(super) fn apply_history_changes(&mut self) -> bool {
        let Some(js) = &mut self.js else { return false };
        let changes = js.take_history_changes();
        let pending_frag_scroll = js.take_pending_fragment_scroll();
        if changes.is_empty() {
            if let Some(frag) = pending_frag_scroll {
                self.apply_fragment_scroll(frag);
            }
            return false;
        }
        self.resolve_base_url = js.document_base_url.clone();
        let live_name = ferrum_js::frames::window_name(js);
        let live_window_name = (!live_name.is_empty()).then_some(live_name);
        self.window_name = live_window_name.clone();
        let mut last_fragment_scroll = None;
        let mut had_fragment = false;
        for change in changes {
            self.save_history_scroll();
            let document = self
                .entries
                .get(self.history_idx)
                .map_or(self.nav_generation, |e| e.document);
            let blank_creator = self
                .entries
                .get(self.history_idx)
                .and_then(|e| e.blank_creator.clone());
            let method = self
                .entries
                .get(self.history_idx)
                .map_or_else(|| self.document_method.clone(), |e| e.method.clone());
            let entry = Entry {
                document,
                state: change.state,
                scroll: None,
                blank_creator,
                method,
                window_name: live_window_name.clone(),
            };
            self.url = change.url.clone();
            self.write_entry(change.url, entry, change.replace);
            if let Some(frag) = change.fragment_scroll {
                last_fragment_scroll = Some(frag);
                had_fragment = true;
            }
        }
        if let Some(frag) = last_fragment_scroll.or(pending_frag_scroll) {
            self.apply_fragment_scroll(frag);
        }
        if had_fragment {
            self.needs_style_and_layout = true;
        }
        self.needs_repaint = true;
        true
    }

    fn apply_fragment_scroll(&mut self, frag: String) {
        if frag.is_empty() {
            self.pending_fragment = None;
            self.scroll_to_fragment("");
        } else {
            let scrolled = self.scroll_to_fragment(&frag);
            if !scrolled || self.needs_style_and_layout {
                self.pending_fragment = Some(frag);
            } else {
                self.pending_fragment = None;
            }
            if !scrolled {
                return;
            }
        }
        if let Some(js) = &mut self.js {
            let pos = (self.scroll_x / self.zoom, self.scroll_y / self.zoom);
            if js.scroll_pos != pos {
                js.scroll_pos = pos;
                view::notify(js, None);
            }
        }
    }
    pub(super) fn back_is_same_document(&self) -> bool {
        self.js.is_some()
            && self.history_idx > 0
            && self
                .entries
                .get(self.history_idx)
                .zip(self.entries.get(self.history_idx - 1))
                .is_some_and(|(cur, prev)| cur.document == prev.document)
            && self
                .history
                .get(self.history_idx - 1)
                .is_some_and(|prev| self.url.same_origin(prev))
    }
    pub(super) fn forward_is_same_document(&self) -> bool {
        let next_idx = self.history_idx.saturating_add(1);
        self.js.is_some()
            && self
                .entries
                .get(self.history_idx)
                .zip(self.entries.get(next_idx))
                .is_some_and(|(cur, next)| cur.document == next.document)
            && self
                .history
                .get(next_idx)
                .is_some_and(|next| self.url.same_origin(next))
    }
    pub(super) fn step_history(&mut self, delta: i32, storage: &mut BrowserStorage) -> bool {
        self.apply_history_changes();
        if delta == 0 {
            self.reload(storage);
            return true;
        }
        let Some(idx) = self
            .history_idx
            .checked_add_signed(delta as isize)
            .filter(|&i| i < self.entries.len())
        else {
            return false;
        };
        self.save_history_scroll();
        let same = self.entries[idx].document == self.entries[self.history_idx].document
            && self.url.same_origin(&self.history[idx])
            && self.js.is_some();
        #[cfg(windows)]
        {
            let broker_present = self.history_broker().is_some();
            if !same && broker_present && self.js.is_some() {
                // Browser-driven back/forward is forwarded to a process
                // renderer as a command; the child asks the host broker to
                // move, and the host replaces the whole process. Notify the
                // old document before that request blocks on the host.
                // Address-bar navigation and reload never reach the child
                // (documented limitation in `tab::bfcache`).
                self.emit_pagehide(false);
            }
        }
        #[cfg(windows)]
        if let Some(peer) = self.history_broker() {
            let _ = peer.request::<bool>(Service::History, &History::Move(idx));
            // The outer broker navigates across documents. Never treat
            // the about:blank placeholders as actual target addresses.
            if !same {
                return true;
            }
        }
        if !same {
            if self.try_restore_from_bfcache(idx, storage) {
                return true;
            }
            let _ = self.park_current_page();
        }
        self.history_idx = idx;
        let target = self.history[idx].clone();
        let blank_creator = self.entries[idx].blank_creator.clone();
        if same {
            self.restore_entry(target, true);
        } else {
            self.send_navigation_with_blank_creator(
                HttpRequest::get(target),
                false,
                blank_creator,
                storage,
                true,
            );
        }
        true
    }
    pub(super) fn fragment_entry(&mut self, url: Url, push: bool) {
        if self.url != url {
            self.save_history_scroll();
            let document = self
                .entries
                .get(self.history_idx)
                .map_or(self.nav_generation, |e| e.document);
            let blank_creator = self
                .entries
                .get(self.history_idx)
                .and_then(|e| e.blank_creator.clone());
            let method = self
                .entries
                .get(self.history_idx)
                .map_or_else(|| self.document_method.clone(), |e| e.method.clone());
            let window_name = self
                .entries
                .get(self.history_idx)
                .map_or_else(|| self.window_name.clone(), |e| e.window_name.clone());
            self.write_entry(
                url.clone(),
                Entry {
                    document,
                    state: None,
                    scroll: None,
                    blank_creator,
                    method,
                    window_name,
                },
                !push,
            );
            self.restore_entry(url, false);
        } else if let Some(frag) = url.fragment {
            self.apply_fragment_scroll(frag);
        }
    }
    /// Restores history metadata for a document returned from the page cache.
    /// `park_idx` identifies the history entry the cached realm was parked at;
    /// another entry of the same document group (pushState history) is applied
    /// as a real same-document traversal whose `popstate`/`hashchange` events
    /// are returned as a pending traversal so the caller can dispatch them
    /// after `pageshow(persisted=true)`.
    pub(super) fn restore_bfcache_history(
        &mut self,
        idx: usize,
        park_idx: usize,
    ) -> Option<PendingTraversal> {
        let len = self.history.len();
        let target = match self.history.get(idx) {
            Some(url) => url.clone(),
            None => return None,
        };
        let state = self.entries.get(idx).and_then(|entry| entry.state.clone());
        let scroll = self.entries.get(idx).and_then(|entry| entry.scroll);
        let manual = self
            .js
            .as_ref()
            .is_some_and(JsRuntime::manual_scroll_restoration);
        // The parked realm was left exactly at `park_idx`; returning to that
        // entry only has to publish URL/history, not a popstate traversal.
        // Another entry of the same document group (pushState history) is a
        // real same-document traversal with popstate/hashchange; URL/state
        // are published now and the events are delivered after pageshow.
        let same_entry = idx == park_idx;
        let mut pending = None;
        if let Some(js) = &mut self.js {
            if same_entry {
                js.sync_history_position(len, idx);
            } else {
                pending = Some(js.prepare_history_traversal(
                    target.clone(),
                    len,
                    idx,
                    state.as_deref(),
                    true,
                ));
                self.resolve_base_url = js.document_base_url.clone();
            }
        }
        self.url = target.clone();
        // A cached realm is restored into the current browsing context: its
        // `window.name` is the context name carried from the leaving page, so
        // the restored entry's history record must publish the same value.
        let window_name = self.window_name.clone();
        if let Some(entry) = self.entries.get_mut(idx) {
            entry.window_name = window_name;
        }
        if !manual {
            let relayout = self.needs_style_and_layout || !same_entry;
            if let Some((x, y)) = scroll {
                self.pending_fragment = None;
                self.scroll_x = x * self.zoom;
                self.scroll_y = y * self.zoom;
                if relayout {
                    // The cached layout tree still reflects the parked
                    // viewport/theme. Defer clamping to ensure_layout_inner()
                    // after the document is relaid out, matching normal
                    // history restoration through `restore_scroll`.
                    self.restore_scroll = Some((x, y));
                }
            } else if !same_entry {
                if let Some(fragment) = target.fragment.clone() {
                    self.apply_fragment_scroll(fragment);
                } else {
                    self.pending_fragment = None;
                }
            }
            if !relayout {
                self.clamp_scroll();
            }
        }
        if !same_entry {
            self.needs_style_and_layout = true;
        }
        self.needs_repaint = true;
        pending
    }

    fn restore_entry(&mut self, url: Url, pop: bool) {
        self.url = url.clone();
        let window_name = self.window_name.clone();
        if let Some(entry) = self.entries.get_mut(self.history_idx) {
            entry.window_name = window_name;
        }
        let entry = &self.entries[self.history_idx];
        let scroll = entry.scroll;
        let manual = self
            .js
            .as_ref()
            .is_some_and(JsRuntime::manual_scroll_restoration);
        if let Some(js) = &mut self.js {
            js.traverse_history(
                url.clone(),
                self.history.len(),
                self.history_idx,
                entry.state.as_deref(),
                pop,
            );
            self.resolve_base_url = js.document_base_url.clone();
        }
        if !pop || !manual {
            if let Some((x, y)) = scroll {
                self.pending_fragment = None;
                self.scroll_x = x * self.zoom;
                self.scroll_y = y * self.zoom;
                self.clamp_scroll();
            } else if let Some(frag) = url.fragment {
                self.apply_fragment_scroll(frag);
            } else {
                self.pending_fragment = None;
            }
        }
        if let Some(js) = &mut self.js {
            let pos = (self.scroll_x / self.zoom, self.scroll_y / self.zoom);
            if js.scroll_pos != pos {
                js.scroll_pos = pos;
                view::notify(js, None);
            }
        }
        self.needs_style_and_layout = true;
        self.needs_repaint = true;
        // Same-document traversal handlers (`popstate`/`hashchange`) can
        // rename the browsing context; keep the host field and record synced.
        self.capture_window_name_from_js();
    }
}
