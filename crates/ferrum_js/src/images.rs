//! Current HTML image requests. A shared resource has independent load events
//! and decoding promises for each element, including detached new Image().
use crate::JsRuntime;
use crate::value::{JsVal, ObjId, PromiseState};
use crate::web_apis::{DomEventInit, dispatch_dom_event, throw_dom_exception, unwrap_dom_node};
use ferrum_css::MediaViewport;
use ferrum_html::NodeId;
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Default)]
pub(crate) struct ImageTasks {
    changed: BTreeSet<NodeId>,
    done: HashMap<NodeId, bool>,
    waiting: HashMap<NodeId, Vec<ObjId>>,
    ready: BTreeSet<NodeId>,
    active: HashSet<NodeId>,
}
impl ImageTasks {
    pub fn roots(&self) -> impl Iterator<Item = ObjId> + '_ {
        self.waiting.values().flatten().copied()
    }
    pub(crate) fn pinned_nodes(&self, out: &mut HashSet<NodeId>) {
        out.extend(self.changed.iter().copied());
        out.extend(self.waiting.keys().copied());
        out.extend(self.ready.iter().copied());
        out.extend(self.active.iter().copied());
    }
    pub(crate) fn forget_nodes(&mut self, freed: &HashSet<NodeId>) {
        if freed.is_empty() {
            return;
        }
        self.changed.retain(|node| !freed.contains(node));
        self.done.retain(|node, _| !freed.contains(node));
        self.waiting.retain(|node, _| !freed.contains(node));
        self.ready.retain(|node| !freed.contains(node));
        self.active.retain(|node| !freed.contains(node));
    }
    pub(crate) fn discard_realm(&mut self, realm: u16, heap: &crate::value::HeapArena) {
        if realm == 0 {
            return;
        }
        self.waiting.retain(|_, list| {
            list.retain(|id| heap.get(id.0).is_none_or(|o| o.realm != realm));
            !list.is_empty()
        });
    }
}

impl JsRuntime {
    pub fn has_changed_images(&self) -> bool {
        !self.image_tasks.changed.is_empty()
    }

    pub fn changed_images(&mut self) -> BTreeSet<NodeId> {
        std::mem::take(&mut self.image_tasks.changed)
    }

    pub(crate) fn image_attr_changed(&mut self, id: NodeId, key: &str) {
        if !matches!(
            key.to_ascii_lowercase().as_str(),
            "src" | "srcset" | "sizes" | "loading" | "crossorigin"
        ) || !self.doc.as_element(id).is_some_and(|e| e.tag_name == "img")
        {
            return;
        }
        self.image_tasks.changed.insert(id);
        if !key.eq_ignore_ascii_case("loading") {
            self.reset_image(id);
        }
    }

    fn reset_image(&mut self, id: NodeId) {
        if self.doc.image_sources.remove(&id).is_some() { self.view.invalidate(); }
        self.image_tasks.active.remove(&id);
        self.image_tasks.done.remove(&id);
        self.image_tasks.ready.remove(&id);
        self.finish_decodes(id, false);
    }

    pub fn select_image(&mut self, id: NodeId, vp: MediaViewport, scale: f32) -> Option<String> {
        let owner_doc = self.doc.nodes.get(id.0)?.owner_doc;
        let in_child_doc = owner_doc != self.doc.root();
        if in_child_doc
            && self
                .realms
                .connected_realm_for_node(&self.doc, id)
                .is_some_and(|r| r != 0)
        {
            // Connected in-heap child <img> elements are selected and fetched by
            // their visual mirror (using the child's own base URL and CSP) and
            // synchronized back through `sync_mirror_images()`.
            return None;
        }
        let next = ferrum_layout::select_image_source(&self.doc, id, vp, scale)
            .filter(|(url, _)| !url.contains('\0'));
        let mode = self
            .doc
            .as_element(id)
            .and_then(|e| e.get_attr("crossorigin"))
            .map(|s| s.eq_ignore_ascii_case("use-credentials"));
        let next_resolved = next.map(|(src, d)| {
            let resolved = if in_child_doc {
                self.node_base_url(id)
                    .join_subresource(src)
                    .map(|u| u.to_string())
                    .unwrap_or_else(|_| src.to_owned())
            } else {
                src.to_owned()
            };
            (resolved, d)
        });
        let previous = self.doc.image_sources.get(&id);
        if let (Some((src, d)), Some(old)) = (&next_resolved, previous)
            && old.matches(src, mode)
        {
            if let Some(record) = self.doc.image_sources.get_mut(&id) {
                if record.density != *d {
                    record.density = *d;
                    // Same URL, different density: intrinsic dimensions can
                    // change without any DOM stamp; fingerprint must move.
                    self.view.images_layout_revision =
                        self.view.images_layout_revision.wrapping_add(1);
                    self.view.invalidate();
                    self.dom_mutated = true;
                }
            }
            return None;
        }
        let selection =
            next_resolved.map(|(s, d)| ferrum_html::dom::SelectedImage::new(&s, d, mode));
        if previous.is_some() {
            self.reset_image(id);
        }
        let Some(selected) = selection else {
            self.finish_decodes(id, false);
            return None;
        };
        let url = selected.key().to_owned();
        self.view.invalidate();
        self.doc.image_sources.insert(id, selected);
        // Selection can switch to a different cached resource without any
        // DOM stamp or stylesheet change; incremental layout fingerprints
        // this counter instead of re-deriving intrinsic sizes.
        self.view.images_layout_revision =
            self.view.images_layout_revision.wrapping_add(1);
        self.image_tasks.active.insert(id);
        if self.images.contains_key(&url) {
            self.finish_image(id, true);
            return None;
        }
        Some(url)
    }

    pub fn image_requested_decode(&self, id: NodeId) -> bool {
        self.image_tasks.waiting.contains_key(&id)
    }

    pub fn finish_image(&mut self, id: NodeId, ok: bool) {
        if self.image_tasks.active.remove(&id) {
            self.image_tasks.done.insert(id, ok);
            self.image_tasks.ready.insert(id);
        }
    }

    pub fn finish_image_url(&mut self, src: &str, success: bool) {
        let targets = self
            .image_tasks
            .active
            .iter()
            .filter(|i| {
                self.doc
                    .image_sources
                    .get(i)
                    .is_some_and(|image| image.key() == src)
            })
            .copied()
            .collect::<Vec<_>>();
        for id in targets {
            self.finish_image(id, success);
        }
    }

    pub fn image_done_map(&self) -> &HashMap<NodeId, bool> {
        &self.image_tasks.done
    }

    /// Synchronizes image selection, decoded resources, and load/error completion
    /// state from a visual mirror's `JsRuntime` back onto the live child `<img>`
    /// nodes of `realm` so `complete`, `naturalWidth`/`naturalHeight`, `currentSrc`,
    /// `img.decode()`, and `load`/`error` events stay live.
    pub fn sync_mirror_images(
        &mut self,
        realm: u16,
        mirror_to_live: &HashMap<NodeId, NodeId>,
        mirror_sources: &HashMap<NodeId, ferrum_html::dom::SelectedImage>,
        mirror_done: &HashMap<NodeId, bool>,
        mirror_images: &HashMap<String, ferrum_image::ImageResource>,
    ) {
        if realm == 0 || !self.realms.is_active(realm) {
            return;
        }
        let Some(sub_doc) = self.realms.meta(realm).map(|m| m.document_root) else {
            return;
        };
        for (&mirror_nid, selected) in mirror_sources {
            let Some(&live_nid) = mirror_to_live.get(&mirror_nid) else {
                continue;
            };
            if self
                .doc
                .nodes
                .get(live_nid.0)
                .is_none_or(|n| n.owner_doc != sub_doc)
                || !self
                    .doc
                    .as_element(live_nid)
                    .is_some_and(|e| e.tag_name == "img")
            {
                continue;
            }
            let resolved_source = self
                .node_base_url(live_nid)
                .join_subresource(&selected.source)
                .map(|u| u.to_string())
                .unwrap_or_else(|_| selected.source.clone());
            let normalized = selected.with_source(&resolved_source);
            let mirror_key = selected.key();
            let live_key = normalized.key();
            let same_selection = self.doc.image_sources.get(&live_nid).is_some_and(|old| {
                old.key() == live_key && old.density == normalized.density
            });
            if let Some(res) = mirror_images.get(mirror_key)
                && (!same_selection || !self.images.contains_key(live_key))
            {
                self.images.insert(live_key.to_owned(), res.clone());
            }
            if !same_selection {
                self.doc.image_sources.insert(live_nid, normalized);
                self.view.images_layout_revision =
                    self.view.images_layout_revision.wrapping_add(1);
                self.image_tasks.done.remove(&live_nid);
                self.image_tasks.ready.remove(&live_nid);
                self.image_tasks.active.insert(live_nid);
            }
            if let Some(&ok) = mirror_done.get(&mirror_nid)
                && self.image_tasks.done.get(&live_nid) != Some(&ok)
            {
                self.image_tasks.active.remove(&live_nid);
                self.image_tasks.done.insert(live_nid, ok);
                self.image_tasks.ready.insert(live_nid);
            }
        }
    }

    pub fn has_pending_image_events(&self) -> bool {
        !self.image_tasks.ready.is_empty()
    }

    pub(crate) fn pending_image_realms(&self) -> HashSet<u16> {
        self.image_tasks
            .ready
            .iter()
            .filter_map(|id| {
                self.realms
                    .realm_for_doc(self.doc.nodes.get(id.0)?.owner_doc)
            })
            .collect()
    }

    pub fn flush_image_events(&mut self) {
        let start = self.now_ms();
        // Leave the tail in the live set so changing src, including in an
        // earlier handler, cancels its obsolete event and decode promises.
        let count = self.image_tasks.ready.len().min(32);
        for index in 0..count {
            if self.agent_checkpoint_pending()
                || crate::interrupt::requested()
                || crate::interrupt::yield_requested()
                || (index != 0 && self.now_ms() - start >= 2.)
            {
                break;
            }
            let Some(id) = self.image_tasks.ready.pop_first() else {
                break;
            };
            let Some(&ok) = self.image_tasks.done.get(&id) else {
                continue;
            };
            let target_realm = self
                .realms
                .connected_realm_for_node(&self.doc, id)
                .unwrap_or(0);
            if target_realm != 0 && !self.realms.is_active(target_realm) {
                continue;
            }
            let allow_script = self.scripting_enabled
                && (target_realm == 0 || self.realms.scripts_allowed(target_realm));
            self.with_realm(target_realm, |rt| {
                rt.finish_decodes(id, ok);
                if allow_script {
                    let _ = dispatch_dom_event(
                        rt,
                        Some(id),
                        DomEventInit {
                            event_type: if ok { "load" } else { "error" }.into(),
                            bubbles: false,
                            ..Default::default()
                        },
                    );
                }
            });
        }
    }

    fn finish_decodes(&mut self, id: NodeId, ok: bool) {
        if let Some(pending) = self.image_tasks.waiting.remove(&id) {
            for p in pending {
                let value = if ok {
                    JsVal::Undefined
                } else {
                    throw_dom_exception(self, 0, "EncodingError")
                };
                self.settle_promise(p, value, !ok);
            }
        }
    }
}

pub(crate) fn install(rt: &mut JsRuntime) {
    let proto = rt.dom_interfaces["HTMLImageElement"];
    if let Ok(JsVal::Object(ctor)) = rt.get_prop(&JsVal::Object(rt.global_obj), "Image") {
        rt.set_prop_raw(ctor, "prototype", JsVal::Object(proto));
    }
    rt.set_native_method(proto, "decode", |rt, this, _| {
        let id = unwrap_dom_node(rt, &this)
            .filter(|&i| rt.doc.as_element(i).is_some_and(|e| e.tag_name == "img"))
            .ok_or_else(|| rt.throw_str("TypeError: not an HTMLImageElement"))?;
        let p = rt.create_promise(PromiseState::Pending);
        rt.image_tasks.waiting.entry(id).or_default().push(p);
        if let Some(&ok) = rt.image_tasks.done.get(&id) {
            rt.finish_decodes(id, ok);
        } else if !has_source(rt, id) {
            rt.finish_decodes(id, false);
        } else if !rt.image_tasks.active.contains(&id) {
            rt.image_tasks.changed.insert(id);
            rt.dom_mutated = true;
        }
        Ok(JsVal::Object(p))
    });
}

fn has_source(rt: &JsRuntime, id: NodeId) -> bool {
    rt.doc.image_sources.contains_key(&id)
        || rt.doc.as_element(id).is_some_and(|e| {
            ["src", "srcset"]
                .iter()
                .any(|k| e.get_attr(k).is_some_and(|s| !s.trim().is_empty()))
        })
}

pub(crate) fn get(rt: &mut JsRuntime, id: NodeId, key: &str) -> Option<JsVal> {
    if !matches!(
        key,
        "complete" | "naturalWidth" | "naturalHeight" | "currentSrc" | "width" | "height"
    ) || rt.doc.as_element(id)?.tag_name != "img"
    {
        return None;
    }
    let selection = rt.doc.image_sources.get(&id);
    if key == "complete" {
        return Some(JsVal::Bool(
            !has_source(rt, id) || rt.image_tasks.done.contains_key(&id),
        ));
    }
    if key == "currentSrc" {
        let url = selection.and_then(|image| rt.node_base_url(id).join(&image.source).ok());
        return Some(JsVal::str(
            url.map(|url| url.to_string()).unwrap_or_default(),
        ));
    }
    let width = key == "width" || key == "naturalWidth";
    let natural = selection
        .and_then(|image| {
            let d = &image.density;
            rt.images.get(image.key()).map(|img| {
                if width {
                    img.width as f64 / *d as f64
                } else {
                    img.height as f64 / *d as f64
                }
            })
        })
        .unwrap_or_default();
    if matches!(key, "width" | "height") {
        rt.flush_element_layout(id);
        if let Some(b) = rt.view.boxes.get(&id) {
            return Some(JsVal::Number(
                if width {
                    b.content_width
                } else {
                    b.content_height
                }
                .round() as f64,
            ));
        }
        if let Some(v) = rt
            .doc
            .get_attribute(id, key)
            .and_then(|s| s.parse::<u32>().ok())
        {
            return Some(JsVal::Number(v as f64));
        }
    }
    Some(JsVal::Number(natural.round()))
}
