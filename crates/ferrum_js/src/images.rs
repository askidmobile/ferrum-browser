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
        let next = ferrum_layout::select_image_source(&self.doc, id, vp, scale)
            .filter(|(url, _)| !url.contains('\0'));
        let mode = self
            .doc
            .as_element(id)
            .and_then(|e| e.get_attr("crossorigin"))
            .map(|s| s.eq_ignore_ascii_case("use-credentials"));
        let previous = self.doc.image_sources.get(&id);
        if let (Some((src, d)), Some(old)) = (next, previous)
            && old.matches(src, mode)
        {
            if let Some(record) = self.doc.image_sources.get_mut(&id) {
                if record.density != d {
                    record.density = d;
                    self.view.invalidate();
                    self.dom_mutated = true;
                }
            }
            return None;
        }
        let selection = next.map(|(s, d)| ferrum_html::dom::SelectedImage::new(s, d, mode));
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

    pub fn flush_image_events(&mut self) {
        for id in std::mem::take(&mut self.image_tasks.ready) {
            let Some(&ok) = self.image_tasks.done.get(&id) else {
                continue;
            };
            self.finish_decodes(id, ok);
            if self.scripting_enabled {
                let _ = dispatch_dom_event(
                    self,
                    Some(id),
                    DomEventInit {
                        event_type: if ok { "load" } else { "error" }.into(),
                        bubbles: false,
                        ..Default::default()
                    },
                );
            }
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
        let url = selection.and_then(|image| rt.document_base_url.join(&image.source).ok());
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
        rt.flush_layout();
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
