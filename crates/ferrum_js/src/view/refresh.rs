//! Synchronous layout reads share the stylesheet cache and layout code used
//! by the painter. Invalidation is tied to the document mutation generation.
use super::{BoxMetrics, View};
use crate::JsRuntime;
use ferrum_css::{ComputedStyle, InteractionState, MediaViewport, Stylesheet, parse_stylesheet};
use ferrum_html::{Document, NodeId, NodeKind};
use ferrum_layout::{
    LayoutContext, LayoutNode, LayoutTree, build_layout_tree, measure_text_control,
};
use ferrum_render::FontSystem;
use std::collections::HashMap;
use std::borrow::Cow;
use std::rc::Rc;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct StyleSources {
    pub inline: HashMap<NodeId, (String, Rc<Stylesheet>)>,
    pub external: Vec<(usize, Rc<Stylesheet>)>,
    pub interaction: InteractionState,
    adopted: HashMap<(NodeId, Option<NodeId>), (String, Rc<Stylesheet>)>,
}

// A large stylesheet is usually a single text node. Borrow it while validating
// the CSP and comparing with the previous source, and retain the previous owned
// string on a hit. Multiple text nodes still follow DOM textContent semantics.
fn style_text(doc: &Document, id: NodeId) -> Cow<'_, str> {
    let node = &doc.nodes[id.0];
    if let Some(child) = node.first_child && node.last_child == Some(child)
        && let NodeKind::Text(text) = &doc.nodes[child.0].kind
    {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(doc.text_content(id))
    }
}

impl StyleSources {
    pub fn active(el: &ferrum_html::ElementData, viewport: MediaViewport) -> bool {
        el.get_attr("disabled").is_none()
            && el.get_attr("type").is_none_or(|v| v.trim().is_empty() || v.trim().eq_ignore_ascii_case("text/css"))
            && el.get_attr("media").is_none_or(|v| {
                v.trim().is_empty() || ferrum_css::parser::matches_media_query(v, viewport)
            })
    }

    pub fn collect(
        &mut self,
        doc: &Document,
        scripting: bool,
        csp: Option<&ferrum_net::CspPolicy>,
    ) -> Vec<Rc<Stylesheet>> {
        self.collect_at(doc, scripting, csp, MediaViewport::default())
    }

    pub fn collect_at(
        &mut self,
        doc: &Document,
        scripting: bool,
        csp: Option<&ferrum_net::CspPolicy>,
        viewport: MediaViewport,
    ) -> Vec<Rc<Stylesheet>> {
        let mut fetched: HashMap<(NodeId, &str), &Rc<Stylesheet>> = HashMap::new();
        for (_, sheet) in &self.external {
            if let Some((node, key)) = &sheet.owner {
                fetched.insert((*node, key.as_str()), sheet);
            }
        }
        let mut combined_sheets = Vec::new();
        let mut old_inline = std::mem::take(&mut self.inline);
        for (nid, scope) in doc.active_elements(scripting) {
            let Some(el) = doc.as_element(nid) else {
                continue;
            };
            if matches!(el.tag_name.as_str(), "link" | "style") && !Self::active(el, viewport) {
                continue;
            }
            let external = |href: &str| {
                let sheet = fetched.get(&(nid, href))?;
                if sheet.scope == scope {
                    Some(Rc::clone(sheet))
                } else {
                    let mut copy = sheet.as_ref().clone();
                    copy.scope = scope;
                    Some(Rc::new(copy))
                }
            };
            if el.tag_name == "style" {
                let text = style_text(doc, nid);
                if text.trim().is_empty()
                    || csp.is_some_and(|p| !p.allows_style_source(el.get_attr("nonce"), &text))
                {
                    continue;
                }
                let (source, sheet) = old_inline
                    .remove(&nid)
                    .filter(|(prev, sheet)| prev.as_str() == text && sheet.scope == scope)
                    .unwrap_or_else(|| {
                        let mut sheet = parse_stylesheet(&text);
                        sheet.scope = scope;
                        (text.into_owned(), Rc::new(sheet))
                    });
                self.inline.insert(nid, (source, Rc::clone(&sheet)));
                // @imports precede the enclosing sheet's declarations.
                combined_sheets.extend(
                    sheet
                        .import_rules
                        .iter()
                        .filter(|imp| imp.is_active(viewport))
                        .filter_map(|imp| external(&imp.url)),
                );
                combined_sheets.push(sheet);
            } else if el.tag_name == "link"
                && el.get_attr("disabled").is_none()
                && el.get_attr("rel").is_some_and(|r| {
                    r.split_ascii_whitespace()
                        .any(|s| s.eq_ignore_ascii_case("stylesheet"))
                })
                && let Some(sheet) = el.get_attr("href").and_then(external)
            {
                combined_sheets.push(sheet);
            }
        }
        // Constructable stylesheets adopted via `document.adoptedStyleSheets` and
        // `shadowRoot.adoptedStyleSheets` participate after DOM `<style>`/`<link>`
        // in their respective document or shadow root scope.
        let mut old_adopted = std::mem::take(&mut self.adopted);
        for (style_nid, scope) in doc.all_adopted_stylesheets() {
            let text = style_text(doc, style_nid);
            if text.trim().is_empty() {
                continue;
            }
            let key = (style_nid, scope);
            let (source, sheet) = old_adopted
                .remove(&key)
                .filter(|(prev, sheet)| prev.as_str() == text && sheet.scope == scope)
                .or_else(|| {
                    self.adopted
                        .get(&key)
                        .filter(|(prev, sheet)| prev.as_str() == text && sheet.scope == scope)
                        .cloned()
                })
                .unwrap_or_else(|| {
                    let mut sheet = parse_stylesheet(&text);
                    sheet.scope = scope;
                    (text.into_owned(), Rc::new(sheet))
                });
            self.adopted.insert(key, (source, Rc::clone(&sheet)));
            combined_sheets.push(sheet);
        }
        combined_sheets
    }
}
fn visit_into(
    boxes: &mut HashMap<NodeId, BoxMetrics>,
    doc: &Document,
    node: &LayoutNode,
    fonts: &mut FontSystem,
) -> ferrum_layout::ScrollExtent {
    let client = node.dims.padding_box();
    let extent = node.scroll_content_extent(|child| visit_into(boxes, doc, child, fonts));
    if let Some(id) = node.dom_node {
        let limit_x = node.horizontal_scroll_limit(extent);
        let mut m = BoxMetrics {
            content_width: node.dims.content.width,
            content_height: node.dims.content.height,
            client_width: client.width,
            client_height: client.height,
            left: node.dims.border.left,
            top: node.dims.border.top,
            margin: node.dims.margin,
            scroll_width: client.width + limit_x.abs(),
            scroll_left_min: limit_x.min(0.),
            scroll_height: (extent.bottom - client.y).max(client.height),
        };
        if let Some(e) = doc.as_element(id)
            && e.tag_name == "textarea"
        {
            let (w, h) = measure_text_control(fonts, node, e);
            let pad = node.dims.padding;
            m.scroll_height = m.scroll_height.max(h + pad.top + pad.bottom);
            m.scroll_width = m.scroll_width.max(w + pad.left + pad.right);
        }
        boxes.insert(id, m);
    }
    node.propagated_scroll_extent(extent)
}
fn visit(view: &mut View, doc: &Document, node: &LayoutNode, fonts: &mut FontSystem) -> ferrum_layout::ScrollExtent {
    visit_into(&mut view.boxes, doc, node, fonts)
}

impl View {
    pub fn invalidate(&mut self) {
        self.generation = None;
        self.visual_generation = None;
        self.style_generation = None;
        self.fallback_styles.clear();
        self.fallback_key = None;
        self.prepared = false;
    }

    /// A geometry read or ResizeObserver may already have produced the
    /// tree for this paint. Only offer that result once and verify every
    /// cascade input before the tab updates its interaction snapshot.
    pub fn take_prepared(
        &mut self,
        doc: &Document,
        sheets: &[Rc<Stylesheet>],
        viewport: MediaViewport,
        interaction: &InteractionState,
    ) -> Option<Rc<LayoutTree>> {
        if std::mem::take(&mut self.prepared)
            && self.visual_generation == Some(doc.visual_generation)
            && self.cascade.covers(sheets, viewport)
            && &self.sources.interaction == interaction
        {
            self.layout.clone()
        } else {
            None
        }
    }
    pub(crate) fn begin_tick(&mut self) {
        self.layout_cost = Duration::ZERO;
        self.pending_measurements = 3;
        self.positioned_measurements = 2;
        self.overflow_measurements = 16;
    }
    pub fn capture(
        &mut self,
        doc: &Document,
        bounds: &mut HashMap<NodeId, (f32, f32, f32, f32)>,
        tree: &LayoutTree,
        styles: Rc<HashMap<NodeId, ComputedStyle>>,
        fonts: &mut FontSystem,
    ) {
        bounds.clear();
        bounds.extend(
            tree.node_bounds
                .iter()
                .map(|(&id, r)| (id, (r.x, r.y, r.width, r.height))),
        );
        self.generation = Some(doc.dirty_generation);
        self.visual_generation = Some(doc.visual_generation);
        self.style_generation = Some(doc.visual_generation);
        self.capture_epoch = self.capture_epoch.wrapping_add(1).max(1);
        self.prepared = false;
        self.observers.dirty = true;
        self.styles = styles;
        self.fallback_styles.clear();
        self.fallback_key = None;
        self.boxes.clear();
        let extent = visit(self, doc, tree.root(), fonts);
        self.content_size = (extent.right, tree.content_height);
        // A CSSOM read can force layout before the next paint. Remove stale
        // offsets immediately when the scrollport resized or stopped clipping.
        for (values, horizontal) in [(&mut self.offsets_x, true), (&mut self.offsets, false)] {
            if values.is_empty() {
                continue;
            }
            values.retain(|id, value| {
                if doc.nodes.get(id.0).is_some_and(|n| n.owner_doc != doc.root()) {
                    return true;
                }
                let (Some(s), Some(m)) = (self.styles.get(id), self.boxes.get(id)) else {
                    return false;
                };
                let (x, y) = m.limits(s);
                let limit = if horizontal { x } else { y };
                *value = value.clamp(limit.min(0.), limit.max(0.));
                *value != 0.
            });
        }
    }
}
impl JsRuntime {
    /// Both synchronous CSSOM reads and paints settle the same container
    /// queries. Every pass starts with the unanimated cascade; layout uses
    /// the previous pass's content-box sizes, never its painted bounds.
    pub fn layout_with_containers(
        &mut self,
        styles: &mut Rc<HashMap<NodeId, ComputedStyle>>,
        sheets: &[Rc<Stylesheet>],
        vp: MediaViewport,
        images: Option<&HashMap<String, ferrum_image::ImageResource>>,
    ) -> Rc<LayoutTree> {
        for round in 0.. {
            let tree = self.view.text_layout.build(LayoutContext {
                doc: &self.doc,
                styles,
                fonts: &mut self.fonts,
                images: images.unwrap_or(&self.images),
                viewport_w: vp.width,
                viewport_h: vp.height,
            });
            // One additional pass per depth of nested changes. Guard sites
            // with pathological depth or unstable layout against a spin.
            if round >= 8 || (!self.view.cascade.has_sizes() &&
                !styles.values().any(|s|s.container_type != ferrum_css::ContainerType::Normal))
                || !self.view.cascade.update_sizes(tree.container_sizes())
            {
                return Rc::new(tree);
            }
            let mut next = self.view.cascade.compute(
                &self.doc, sheets, vp, &self.view.sources.interaction,
            );
            self.sample_animations(&mut next, sheets);
            ferrum_layout::resolve_line_heights(&mut next, &mut self.fonts);
            *styles = Rc::new(next);
        }
        unreachable!()
    }

    pub(crate) fn clear_child_layout_metrics(&mut self, realm: u16) {
        self.view.child_projected.borrow_mut().remove(&realm);
        let old = self.realms.take_layout_nodes(realm);
        if old.is_empty() {
            return;
        }
        let styles = Rc::make_mut(&mut self.view.styles);
        for nid in old {
            self.node_bounds.remove(&nid);
            self.view.boxes.remove(&nid);
            styles.remove(&nid);
            self.view.offsets.remove(&nid);
            self.view.offsets_x.remove(&nid);
        }
    }

    fn child_layout_version(&self, sub_doc: NodeId, vp: (f32, f32)) -> u64 {
        let mut h = crate::realms::live_subdoc_version(self, sub_doc, 0);
        h ^= self.view.capture_epoch.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        h = h.rotate_left(13) ^ (vp.0.to_bits() as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h = h.rotate_left(17) ^ (vp.1.to_bits() as u64).wrapping_mul(0x94d0_49bb_1331_11eb);
        h ^= ((self.dark_mode as u64) << 1) | (self.reduced_motion as u64);
        h
    }

    #[allow(clippy::too_many_arguments)]
    fn publish_mirror_layout_inner(
        &mut self,
        realm: u16,
        mirror_doc: Rc<Document>,
        mirror_to_live: &HashMap<NodeId, NodeId>,
        tree: Rc<LayoutTree>,
        styles: Rc<HashMap<NodeId, ComputedStyle>>,
        svg_sprites: Option<Rc<ferrum_image::svg::SvgSprites>>,
        version: Option<u64>,
    ) {
        if realm == 0 || !self.realms.is_active(realm) {
            return;
        }
        self.view.child_projected.borrow_mut().remove(&realm);
        let mut tmp_boxes = HashMap::new();
        let extent = self.with_realm(realm, |rt| {
            visit_into(&mut tmp_boxes, &mirror_doc, tree.root(), &mut rt.fonts)
        });
        let content_size = (extent.right, tree.content_height);
        let mut new_nodes = Vec::with_capacity(mirror_to_live.len());
        let mut live_to_mirror = HashMap::with_capacity(mirror_to_live.len());
        let mut clean_mirror_to_live = HashMap::with_capacity(mirror_to_live.len());
        let main_root = self.doc.root();
        let live_styles = Rc::make_mut(&mut self.view.styles);
        for (&mirror_id, &live_id) in mirror_to_live {
            if live_id == main_root
                || self
                    .doc
                    .nodes
                    .get(live_id.0)
                    .is_none_or(|n| n.owner_doc == main_root)
            {
                continue;
            }
            live_to_mirror.insert(live_id, mirror_id);
            clean_mirror_to_live.insert(mirror_id, live_id);
            let mut touched = false;
            if let Some(r) = tree.node_bounds.get(&mirror_id) {
                self.node_bounds
                    .insert(live_id, (r.x, r.y, r.width, r.height));
                touched = true;
            }
            if let Some(&bm) = tmp_boxes.get(&mirror_id) {
                self.view.boxes.insert(live_id, bm);
                touched = true;
            }
            if let Some(st) = styles.get(&mirror_id) {
                live_styles.insert(live_id, st.clone());
                touched = true;
            }
            if touched {
                new_nodes.push(live_id);
            }
        }
        let new_set: std::collections::HashSet<NodeId> = new_nodes.iter().copied().collect();
        let (prev_ver, prev_nodes) = self.realms.update_layout_cache(
            realm,
            version,
            content_size,
            new_nodes,
            tree,
            live_to_mirror,
            clean_mirror_to_live,
            Some(mirror_doc),
            Some(styles),
            svg_sprites,
        );
        if prev_ver != version && !self.view.observers.active.is_empty() {
            self.view.observers.dirty = true;
        }
        if !prev_nodes.is_empty() {
            let live_styles = Rc::make_mut(&mut self.view.styles);
            for old in prev_nodes {
                if !new_set.contains(&old) {
                    self.node_bounds.remove(&old);
                    self.view.boxes.remove(&old);
                    live_styles.remove(&old);
                    self.view.offsets.remove(&old);
                    self.view.offsets_x.remove(&old);
                }
            }
        }
        crate::realms::sync_in_heap_frame_viewports(self);
    }

    /// Remaps and stores loaded external stylesheets from a visual mirror `Tab`
    /// onto an active in-heap child realm so `getComputedStyle()` and synchronous
    /// child reflows see the fetched CSS immediately (even before the mirror paints).
    pub fn sync_mirror_stylesheets(
        &mut self,
        realm: u16,
        mirror_to_live: &HashMap<NodeId, NodeId>,
        external_sheets: &[(usize, Rc<Stylesheet>)],
        mirror_loading: bool,
    ) -> bool {
        if !self.realms.is_active(realm) {
            return false;
        }
        if external_sheets.is_empty() && mirror_loading {
            return false;
        }
        let remapped: Vec<(usize, Rc<Stylesheet>)> = external_sheets
            .iter()
            .filter_map(|(order, sheet)| {
                let (mirror_nid, href) = sheet.owner.as_ref()?;
                let &live_nid = mirror_to_live.get(mirror_nid)?;
                let mut copy = sheet.as_ref().clone();
                copy.owner = Some((live_nid, href.clone()));
                if let Some(scope) = copy.scope {
                    copy.scope = mirror_to_live.get(&scope).copied();
                }
                Some((*order, Rc::new(copy)))
            })
            .collect();
        let prev = self.realms.external_stylesheets_for(realm);
        let changed = prev.len() != remapped.len()
            || prev.iter().zip(remapped.iter()).any(|((ao, as_), (bo, bs_))| {
                ao != bo
                    || as_.owner != bs_.owner
                    || as_.scope != bs_.scope
                    || as_.rules.len() != bs_.rules.len()
                    || as_.font_faces.len() != bs_.font_faces.len()
            });
        if changed {
            self.realms.set_external_stylesheets(realm, remapped);
            self.realms.invalidate_layout(realm);
        }
        changed
    }

    /// Publishes layout metrics and loaded external stylesheets computed by a
    /// visual mirror `Tab` back onto the corresponding live nodes of an active
    /// in-heap child realm.
    #[allow(clippy::too_many_arguments)]
    pub fn publish_mirror_layout(
        &mut self,
        realm: u16,
        mirror_doc: &Document,
        mirror_to_live: &HashMap<NodeId, NodeId>,
        tree: Rc<LayoutTree>,
        styles: Rc<HashMap<NodeId, ComputedStyle>>,
        svg_sprites: Rc<ferrum_image::svg::SvgSprites>,
        external_sheets: &[(usize, Rc<Stylesheet>)],
        mirror_loading: bool,
    ) {
        let Some(sub_doc) = self
            .realms
            .meta(realm)
            .filter(|m| m.active)
            .map(|m| m.document_root)
        else {
            return;
        };
        let _ = self.sync_mirror_stylesheets(realm, mirror_to_live, external_sheets, mirror_loading);
        let vp = self.realms.viewport_size_resolved(realm, self.viewport_size);
        let ver = self.child_layout_version(sub_doc, vp);
        if self.realms.layout_matches(realm, ver, &tree) {
            return;
        }
        self.publish_mirror_layout_inner(
            realm,
            Rc::new(mirror_doc.clone()),
            mirror_to_live,
            tree,
            styles,
            Some(svg_sprites),
            Some(ver),
        );
    }

    pub(crate) fn ensure_realm_viewport_fresh(&mut self, realm: u16) {
        if realm == 0 || ferrum_platform::stack_is_low() {
            return;
        }
        let Some((frame_node, parent_realm)) = self
            .realms
            .meta(realm)
            .filter(|m| m.active)
            .and_then(|m| m.frame_node.map(|f| (f, m.parent_realm.unwrap_or(0))))
        else {
            return;
        };
        if parent_realm == 0 {
            if crate::web_apis::is_connected_to_main_doc(&self.doc, frame_node)
                && (!self.node_bounds.contains_key(&frame_node) || self.pending_layout())
            {
                self.reflow(Some(frame_node), false);
            }
            self.sync_in_heap_frame_viewports();
        } else {
            self.flush_child_realm_layout(parent_realm);
            self.sync_in_heap_frame_viewports();
        }
    }

    pub fn ensure_child_layout(&mut self, realm: u16) {
        self.flush_child_realm_layout(realm);
    }

    pub(crate) fn flush_child_realm_layout(&mut self, realm: u16) {
        if realm == 0 || ferrum_platform::stack_is_low() {
            return;
        }
        let Some((frame_node, parent_realm, sub_doc, scripts_allowed)) = self
            .realms
            .meta(realm)
            .filter(|m| m.active)
            .and_then(|m| {
                m.frame_node.map(|f| {
                    (
                        f,
                        m.parent_realm.unwrap_or(0),
                        m.document_root,
                        m.scripts_allowed,
                    )
                })
            })
        else {
            return;
        };
        // Ensure the owning parent document (main doc or enclosing child realm) has
        // been laid out so this child picks up its real CSS `<iframe>` box size.
        if parent_realm == 0 {
            if crate::web_apis::is_connected_to_main_doc(&self.doc, frame_node)
                && (!self.node_bounds.contains_key(&frame_node) || self.pending_layout())
            {
                self.reflow(Some(frame_node), false);
                self.sync_in_heap_frame_viewports();
            }
        } else {
            self.flush_child_realm_layout(parent_realm);
        }
        let vp_size = self.realms.viewport_size_resolved(realm, self.viewport_size);
        let ver = self.child_layout_version(sub_doc, vp_size);
        if self.realms.layout_version_for(realm) == Some(ver) {
            return;
        }
        let Some(mut mirror) = crate::realms::clone_in_heap_frame_doc(self, frame_node) else {
            return;
        };
        if !self.doc.image_sources.is_empty() {
            for (&mirror_nid, &live_nid) in &mirror.mirror_to_live {
                if let Some(selected) = self.doc.image_sources.get(&live_nid) {
                    mirror.doc.image_sources.insert(mirror_nid, selected.clone());
                }
            }
        }
        let vp = MediaViewport {
            width: vp_size.0.max(1.0),
            height: vp_size.1.max(1.0),
            dark_mode: self.dark_mode,
            reduced_motion: self.reduced_motion,
        };
        let mut sources = StyleSources::default();
        let saved_ext = self.realms.external_stylesheets_for(realm);
        if !saved_ext.is_empty() {
            let live_to_mirror: HashMap<NodeId, NodeId> = mirror
                .mirror_to_live
                .iter()
                .map(|(&m, &l)| (l, m))
                .collect();
            sources.external = saved_ext
                .iter()
                .filter_map(|(order, sheet)| {
                    let (live_nid, href) = sheet.owner.as_ref()?;
                    let &mirror_nid = live_to_mirror.get(live_nid)?;
                    let mut copy = sheet.as_ref().clone();
                    copy.owner = Some((mirror_nid, href.clone()));
                    if let Some(scope) = copy.scope {
                        copy.scope = live_to_mirror.get(&scope).copied();
                    }
                    Some((*order, Rc::new(copy)))
                })
                .collect();
        }
        let sheets = sources.collect_at(
            &mirror.doc,
            self.scripting_enabled && scripts_allowed,
            mirror.csp.as_ref(),
            vp,
        );
        let mut cascade = ferrum_css::style::StyleCache::default();
        let interaction = InteractionState {
            focused: mirror.focused,
            ..Default::default()
        };
        let mut styles_map = cascade.compute(&mirror.doc, &sheets, vp, &interaction);
        if !mirror.animations.is_empty() {
            Self::apply_mirrored_effects_for(&mirror.animations, vp_size, &mut styles_map);
        }
        let (styles, tree) = self.with_realm(realm, |rt| {
            ferrum_layout::resolve_line_heights(&mut styles_map, &mut rt.fonts);
            let mut styles = Rc::new(styles_map);
            let tree = {
                let mut round = 0usize;
                loop {
                    let candidate = build_layout_tree(LayoutContext {
                        doc: &mirror.doc,
                        styles: &styles,
                        fonts: &mut rt.fonts,
                        images: &rt.images,
                        viewport_w: vp.width,
                        viewport_h: vp.height,
                    });
                    if round >= 8
                        || (!cascade.has_sizes()
                            && !styles
                                .values()
                                .any(|s| s.container_type != ferrum_css::ContainerType::Normal))
                        || !cascade.update_sizes(candidate.container_sizes())
                    {
                        break candidate;
                    }
                    round += 1;
                    let mut next = cascade.compute(&mirror.doc, &sheets, vp, &interaction);
                    if !mirror.animations.is_empty() {
                        Self::apply_mirrored_effects_for(&mirror.animations, vp_size, &mut next);
                    }
                    ferrum_layout::resolve_line_heights(&mut next, &mut rt.fonts);
                    styles = Rc::new(next);
                }
            };
            (styles, tree)
        });
        self.publish_mirror_layout_inner(
            realm,
            Rc::new(mirror.doc),
            &mirror.mirror_to_live,
            Rc::new(tree),
            styles,
            None,
            Some(ver),
        );
    }

    pub(crate) fn flush_element_style(&mut self, id: NodeId) {
        let force_display = self.has_stale_display_animation_on_ancestor(id);
        self.flush_element_inner(id, force_display);
    }

    /// Recomputes styles without running layout for layout-independent `getComputedStyle`
    /// queries when no `@container` queries are active. Leaves `visual_generation` stale
    /// so any subsequent geometry read or paint still runs layout cleanly.
    pub(crate) fn flush_element_style_only(&mut self, id: NodeId) {
        if ferrum_platform::stack_is_low() {
            return;
        }
        if !crate::web_apis::is_connected_to_main_doc(&self.doc, id) {
            if let Some(realm) = self.realms.connected_realm_for_node(&self.doc, id) {
                self.flush_child_realm_layout(realm);
                return;
            }
            self.view.boxes.remove(&id);
            self.node_bounds.remove(&id);
            return;
        }
        if self.realms.current != 0 {
            self.with_realm(0, |rt| rt.flush_element_style_only(id));
            return;
        }
        let force_display = self.has_stale_display_animation_on_ancestor(id);
        if (self.view.visual_generation == Some(self.doc.visual_generation)
            || self.view.style_generation == Some(self.doc.visual_generation))
            && !force_display
        {
            return;
        }
        if self.view.cascade.has_sizes() {
            self.flush_element_inner(id, force_display);
            return;
        }
        if self.view.layout_cost >= Duration::from_millis(60)
            && self.view.styles.contains_key(&id)
            && !self.restyled_since_layout(id)
        {
            return;
        }
        let started = Instant::now();
        let vp = MediaViewport {
            width: self.viewport_size.0.max(120.),
            height: self.viewport_size.1.max(120.),
            dark_mode: self.dark_mode,
            reduced_motion: self.reduced_motion,
        };
        let sheets = self.view.sources.collect_at(
            &self.doc,
            self.scripting_enabled,
            self.csp.as_ref(),
            vp,
        );
        if sheets
            .iter()
            .any(|s| s.rules.iter().any(|r| !r.containers.is_empty()))
        {
            self.flush_element_inner(id, force_display);
            return;
        }
        self.view.sources.interaction.focused = self.focused_node_in_main_doc();
        let style_count_hint = self.doc.nodes.len();
        let styles = self.with_perf_stage(
            crate::PerfStage::Style,
            |_| format!("Forced style ({style_count_hint} nodes)"),
            |rt| {
                let mut s = rt.view.cascade.compute(
                    &rt.doc,
                    &sheets,
                    vp,
                    &rt.view.sources.interaction,
                );
                rt.sample_animations(&mut s, &sheets);
                ferrum_layout::resolve_line_heights(&mut s, &mut rt.fonts);
                s
            },
        );
        self.view.styles = Rc::new(styles);
        self.view.fallback_styles.clear();
        self.view.fallback_key = None;
        self.view.style_generation = Some(self.doc.visual_generation);
        self.view.layout_cost += started.elapsed();
    }

    pub(crate) fn flush_element_layout(&mut self, id: NodeId) {
        let force_display = self.has_stale_display_animation();
        self.flush_element_inner(id, force_display);
    }

    fn flush_element_inner(&mut self, id: NodeId, force_display_anim: bool) {
        if !crate::web_apis::is_connected_to_main_doc(&self.doc, id) {
            if let Some(realm) = self.realms.connected_realm_for_node(&self.doc, id) {
                self.flush_child_realm_layout(realm);
                return;
            }
            self.view.boxes.remove(&id);
            self.node_bounds.remove(&id);
            return;
        }
        if self.view.visual_generation == Some(self.doc.visual_generation) && !force_display_anim {
            if !self.needs_transform_sync_for(Some(id)) || self.sync_animated_layers(Some(id)) {
                return;
            }
            self.view.visual_generation = None;
        }
        self.reflow_ex(Some(id), false, force_display_anim);
    }

    pub(super) fn flush_box_metric(&mut self, id: NodeId, metric: &str) {
        self.flush_element_layout(id);
        if !self.pending_layout() || self.view.overflow_measurements == 0
            || !self.node_bounds.contains_key(&id)
        {
            return;
        }
        // Truncation scripts measure overflow repeatedly while replacing text,
        // then position a control at the offset of a trailing inline box.
        // Neither the container nor that box needs to have been restyled.
        let clipped = |node: NodeId| self.view.styles.get(&node).is_some_and(|s| s.overflow_hidden);
        let owner = match metric {
            "scrollWidth" | "scrollHeight" if clipped(id) => id,
            "offsetLeft" | "offsetTop" => {
                let mut ancestor = self.doc.nodes[id.0].parent;
                loop {
                    let Some(parent) = ancestor else { return };
                    if clipped(parent) {
                        break parent;
                    }
                    ancestor = self.doc.nodes[parent.0].parent;
                }
            }
            _ => return,
        };
        if let Some(generation) = self.view.generation
            && self.doc.has_recent_content_change(owner, generation)
        {
            self.view.overflow_measurements -= 1;
            self.reflow(Some(id), true);
        }
    }

    pub(crate) fn flush_layout(&mut self) {
        self.reflow(None, false);
    }

    pub(crate) fn pending_layout(&self) -> bool {
        self.view.visual_generation != Some(self.doc.visual_generation)
    }

    /// A rendering opportunity needs a current snapshot independently of the
    /// amount of layout work already forced by individual CSSOM reads.
    pub(crate) fn flush_for_observers(&mut self) {
        self.reflow(None, true);
    }

    fn restyled_since_layout(&self, mut id: NodeId) -> bool {
        let Some(generation) = self.view.generation else {
            return true;
        };
        loop {
            if self
                .doc
                .as_element(id)
                .is_some_and(|e| e.attribute_generation > generation)
            {
                return true;
            }
            let parent = self
                .doc
                .assigned_slot(id)
                .or(self.doc.nodes[id.0].parent)
                .or_else(|| self.doc.shadow(id).map(|root| root.host));
            let Some(next) = parent else { return false };
            id = next;
        }
    }

    /// Apply the current paint-only animation sample (notably animated
    /// transforms) to the script-side layout snapshot without a full reflow,
    /// so synchronous geometry reads and observers see up-to-date positions.
    pub(crate) fn sync_animated_layers(&mut self, target: Option<NodeId>) -> bool {
        if !self.needs_transform_sync_for(target) {
            return false;
        }
        let sample = if self.has_culled_animations() {
            self.animation_sample_including_culled()
        } else {
            self.animation_sample()
        };
        let Some((layers, true)) = sample else {
            return false;
        };
        let Some(tree) = self.view.layout.as_mut() else {
            return false;
        };
        Rc::make_mut(tree).update_layers(&layers);
        Rc::make_mut(&mut self.view.styles).extend(layers);
        self.view.projected.borrow_mut().take();
        self.view.forked = true;
        for (&nid, rect) in &tree.node_bounds {
            self.node_bounds
                .insert(nid, (rect.x, rect.y, rect.width, rect.height));
        }
        true
    }

    fn reflow(&mut self, target: Option<NodeId>, rendering: bool) {
        let force_display_anim = self.has_stale_display_animation();
        self.reflow_ex(target, rendering, force_display_anim);
    }

    fn reflow_ex(&mut self, target: Option<NodeId>, rendering: bool, force_display_anim: bool) {
        if ferrum_platform::stack_is_low() {
            return;
        }
        // `reflow()` always lays out the top-level document (realm 0). If a child
        // realm triggered a parent layout flush, switch back to realm 0 so the
        // main document uses its own viewport, scroll offset, and CSP.
        if self.realms.current != 0 {
            self.with_realm(0, |rt| rt.reflow_ex(target, rendering, force_display_anim));
            return;
        }
        if self.view.visual_generation == Some(self.doc.visual_generation) && !force_display_anim {
            if rendering {
                return;
            }
            if !self.needs_transform_sync_for(target) || self.sync_animated_layers(target) {
                return;
            }
            self.view.visual_generation = None;
        }
        // A script may interleave mutations and geometry reads in a loop.
        // Bound forced reflows per event turn. The next paint always
        // publishes the final layout, independent of this budget.
        if !rendering && self.view.layout_cost >= Duration::from_millis(60) {
            let Some(id) = target else {
                return;
            };
            // A class, inline style or inherited custom property on a parent
            // can resize its descendants even if their own attributes did not
            // change. Reserve a few forced reads for these and new boxes.
            if self.node_bounds.contains_key(&id) && !self.restyled_since_layout(id) {
                return;
            }
            if self.view.pending_measurements > 0 {
                self.view.pending_measurements -= 1;
            } else if self.view.positioned_measurements > 0
                && self.view.styles.get(&id).is_some_and(|style| {
                    matches!(style.position, ferrum_css::Position::Fixed | ferrum_css::Position::Absolute)
                })
                && self.doc.as_element(id).is_some_and(|el| {
                    self.view.generation.is_some_and(|g| el.attribute_generation > g)
                })
            {
                // Dialogs and popovers often measure, constrain their size to
                // the viewport, then center themselves in the same task. A
                // stale second measurement leaves controls off-screen. This
                // extra allowance applies only to a directly restyled box.
                self.view.positioned_measurements -= 1;
            } else {
                return;
            }
        }
        let started = Instant::now();
        let vp = MediaViewport {
            width: self.viewport_size.0.max(120.),
            height: self.viewport_size.1.max(120.),
            dark_mode: self.dark_mode,
            reduced_motion: self.reduced_motion,
        };
        let sheets = self.view.sources.collect_at(
            &self.doc, self.scripting_enabled, self.csp.as_ref(), vp,
        );
        self.view.sources.interaction.focused = self.focused_node_in_main_doc();
        let node_count = self.doc.nodes.len();
        let styles = self.with_perf_stage(
            crate::PerfStage::Style,
            |_| format!("Forced style ({node_count} nodes)"),
            |rt| {
                let mut s = rt.view.cascade.compute(
                    &rt.doc,
                    &sheets,
                    vp,
                    &rt.view.sources.interaction,
                );
                rt.sample_animations(&mut s, &sheets);
                ferrum_layout::resolve_line_heights(&mut s, &mut rt.fonts);
                s
            },
        );
        let mut styles = Rc::new(styles);
        // Fingerprint of this pass's inputs, shared by the incremental
        // attempt below and the full rebuild fallback.
        let mut fp = {
            let probe = LayoutContext {
                doc: &self.doc,
                styles: &styles,
                fonts: &mut self.fonts,
                images: &self.images,
                viewport_w: vp.width,
                viewport_h: vp.height,
            };
            ferrum_layout::compute_fingerprint(
                &probe,
                &sheets,
                self.view.images_layout_revision,
                &self.view.sources.interaction,
                vp.dark_mode,
                vp.reduced_motion,
            )
        };
        fp.animations_active = self.any_node_has_active_animation(&styles);
        fp.style_feedback = self.view.cascade.has_sizes()
            || styles
                .values()
                .any(|s| s.container_type != ferrum_css::ContainerType::Normal);
        // Try the incremental relayout of the script-side tree first. A
        // geometry read must observe every previous write: the update runs
        // before the answer is served, guided by DOM subtree stamps.
        let mut incremental: Option<Rc<LayoutTree>> = None;
        if let Some(mut rc) = self.view.layout.take() {
            // Plan while the tree is still shared: an ineligible pass must
            // not pay for the `Rc::make_mut` deep clone.
            let prev_styles = self.view.layout_styles.upgrade();
            let plan = ferrum_layout::plan_update(
                &rc,
                &LayoutContext {
                    doc: &self.doc,
                    styles: &styles,
                    fonts: &mut self.fonts,
                    images: &self.images,
                    viewport_w: vp.width,
                    viewport_h: vp.height,
                },
                &fp,
                prev_styles.as_deref(),
            );
            let updated = match plan {
                Ok(plan) => {
                    let tree = Rc::make_mut(&mut rc);
                    ferrum_layout::apply_update(
                        tree,
                        LayoutContext {
                            doc: &self.doc,
                            styles: &styles,
                            fonts: &mut self.fonts,
                            images: &self.images,
                            viewport_w: vp.width,
                            viewport_h: vp.height,
                        },
                        Some(&mut self.view.text_layout),
                        plan,
                    );
                    // Dropped subtrees' text-cache entries must go.
                    self.view
                        .text_layout
                        .remove_entries(&tree.pruned_dom_ids);
                    true
                }
                Err(_) => false,
            };
            if updated {
                if let Some(t) = Rc::get_mut(&mut rc) {
                    t.fingerprint = Some(fp.clone());
                }
                incremental = Some(rc);
            } else {
                self.view.layout = Some(rc);
            }
        }
        if let Some(tree) = incremental {
            self.view.layout_styles = Rc::downgrade(&styles);
            self.view.capture(
                &self.doc,
                &mut self.node_bounds,
                &tree,
                styles,
                &mut self.fonts,
            );
            self.realms.invalidate_all_layouts();
            self.view.layout = Some(tree);
            self.view.prepared = true;
            self.view.layout_cost += started.elapsed();
            return;
        }
        let style_count = styles.len();
        let mut tree = self.with_perf_stage(
            crate::PerfStage::Layout,
            |_| format!("Forced layout ({style_count} styled)"),
            |rt| rt.layout_with_containers(&mut styles, &sheets, vp, None),
        );
        if tree.fingerprint.is_none()
            && let Some(t) = Rc::get_mut(&mut tree)
        {
            t.fingerprint = Some(fp);
        }
        self.view.layout_styles = Rc::downgrade(&styles);
        self.view.capture(
            &self.doc,
            &mut self.node_bounds,
            &tree,
            styles,
            &mut self.fonts,
        );
        self.realms.invalidate_all_layouts();
        self.view.layout = Some(tree);
        self.view.prepared = true;
        self.view.layout_cost += started.elapsed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_html::parse_html;
    use ferrum_net::{HttpClient, Url};

    #[test]
    fn hidden_ancestor_stops_css_animation_and_unnecessary_observer_reflows() {
        let mut rt = JsRuntime::new(
            parse_html(r#"<style>
                @keyframes spin { from { transform: rotate(0deg) } to { transform: rotate(360deg) } }
                .spinner { animation: spin 1s linear infinite; width:30px; height:30px }
            </style><main id="root" style="display:none"><section><div class="spinner"></div></section></main>"#),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        let root = rt.doc.get_element_by_id("root").unwrap();
        rt.flush_for_observers();
        rt.acknowledge_animation();
        rt.tick_timers_and_raf();
        assert!(!rt.animation_changed());
        assert!(!rt.pending_layout());
        rt.doc.set_attribute(root, "style", "display:contents");
        rt.flush_for_observers();
        rt.acknowledge_animation();
        rt.tick_timers_and_raf();
        assert!(rt.animation_changed());
        rt.doc.set_attribute(root, "style", "display:none");
        rt.flush_for_observers();
        rt.acknowledge_animation();
        rt.tick_timers_and_raf();
        assert!(!rt.animation_changed());
        assert!(!rt.pending_layout());
    }

    #[test]
    fn paint_only_css_animation_skips_view_invalidation_and_observer_reflow() {
        let mut rt = JsRuntime::new(
            parse_html(r#"<style>
                @keyframes shimmer {
                    from { background-position: 200% 0; opacity: 0.4; transform: translateX(0px); }
                    to { background-position: -200% 0; opacity: 1; transform: translateX(10px); }
                }
                @keyframes grow {
                    from { width: 40px; }
                    to { width: 120px; }
                }
                #shimmer {
                    width: 100px;
                    height: 20px;
                    background: linear-gradient(90deg, #eee, #ddd, #eee);
                    background-size: 200% 100%;
                    animation: shimmer 1s linear infinite;
                }
                #grow { width: 40px; height: 20px; }
                #grow.active { animation: grow 1s linear infinite; }
            </style><div id="shimmer"></div><div id="grow"></div>"#),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.eval_script(
            "window.__io = new IntersectionObserver(function() {}); \
             window.__io.observe(document.getElementById('shimmer'));",
        )
        .unwrap();
        rt.flush_for_observers();
        rt.acknowledge_animation();
        // Let initial observer notification run once so `dirty` is cleared.
        rt.tick_timers_and_raf();
        rt.acknowledge_animation();
        let layout_before = Rc::as_ptr(rt.view.layout.as_ref().unwrap());

        // Subsequent paint-only shimmer tick must mark animation dirty for repaint
        // WITHOUT invalidating `rt.view` or triggering `flush_for_observers()`.
        rt.tick_timers_and_raf();
        assert!(rt.animation_changed());
        assert!(!rt.pending_layout());
        assert_eq!(
            Rc::as_ptr(rt.view.layout.as_ref().unwrap()),
            layout_before,
            "paint-only CSS animation must not trigger observer full layout"
        );

        // A layout-affecting animation (`width`) MUST invalidate `rt.view` and
        // rebuild layout during observer flush.
        let grow = rt.doc.get_element_by_id("grow").unwrap();
        rt.doc.set_attribute(grow, "class", "active");
        rt.flush_for_observers();
        rt.acknowledge_animation();
        let layout_before_grow = Rc::as_ptr(rt.view.layout.as_ref().unwrap());
        rt.tick_timers_and_raf();
        assert!(rt.animation_changed());
        assert_ne!(
            Rc::as_ptr(rt.view.layout.as_ref().unwrap()),
            layout_before_grow,
            "layout-affecting width animation must invalidate layout"
        );
    }

    #[test]
    fn transform_animation_refreshes_geometry_for_observers_without_full_layout() {
        let mut rt = JsRuntime::new(
            parse_html(r#"<style>
                @keyframes slide { from { transform: translateX(0px) } to { transform: translateX(6000px) } }
                #mover { width: 50px; height: 20px; animation: slide 1s linear infinite; }
            </style><div id="mover"></div>"#),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.eval_script(
            "window.__io = new IntersectionObserver(function() {}); \
             window.__io.observe(document.getElementById('mover'));",
        )
        .unwrap();
        let mover = rt.doc.get_element_by_id("mover").unwrap();
        rt.flush_for_observers();
        rt.acknowledge_animation();
        rt.tick_timers_and_raf();
        rt.acknowledge_animation();
        let before = rt.node_bounds.get(&mover).copied().unwrap().0;
        std::thread::sleep(Duration::from_millis(60));
        rt.tick_timers_and_raf();
        assert!(!rt.pending_layout(), "transform animation must not invalidate layout");
        let after = rt.node_bounds.get(&mover).copied().unwrap().0;
        assert!(
            (after - before).abs() > 50.,
            "observers must see refreshed animated transform geometry ({before} -> {after})"
        );
    }

    #[test]
    fn clipped_text_measurements_and_trailing_offsets_follow_content_edits() {
        let mut rt = JsRuntime::new(
            parse_html(r#"<style>
              #clip { position:relative; overflow:hidden; width:300px; max-height:60px;
                      font:14px/20px sans-serif; line-height:20px; white-space:pre-wrap }
              #tail { display:inline-block; width:30px; height:16px; vertical-align:top }
            </style><div id="clip"><span id="words">original</span><span id="tail"></span></div><div id="other"></div>"#),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        let clip = rt.doc.get_element_by_id("clip").unwrap();
        rt.flush_element_layout(clip);
        rt.view.layout_cost = Duration::from_millis(200);
        rt.view.pending_measurements = 0;
        let result = rt.eval_script(r#"
            var clipBox=document.getElementById('clip');
            var wordsBox=document.getElementById('words');
            var tailBox=document.getElementById('tail');
            var sizes=[];
            for (var n of [11,6,3,4,2]) {
                wordsBox.textContent = 'x\n'.repeat(n-1) + 'x';
                sizes.push(clipBox.scrollHeight + '/' + clipBox.offsetHeight);
            }
            var wasRight = tailBox.offsetLeft > 0;
            wordsBox.firstChild.data = 'x\nx\n';
            [sizes.join(','),wasRight,tailBox.offsetLeft,tailBox.offsetTop].join('|')
        "#).unwrap();
        assert_eq!(rt.val_to_string(&result), "220/60,120/60,60/60,80/60,40/40|true|0|40");
        let remaining = rt.view.overflow_measurements;
        assert!(remaining > 0 && remaining < 16);
        let other = rt.doc.get_element_by_id("other").unwrap();
        rt.doc.set_text_content(other, "unrelated");
        rt.flush_box_metric(clip, "scrollHeight");
        assert_eq!(rt.view.overflow_measurements, remaining);
        assert!(rt.pending_layout());
        rt.view.begin_tick();
        assert_eq!(rt.view.overflow_measurements, 16);
    }

    #[test]
    fn measuring_a_constrained_dialog_uses_its_new_height_with_a_busy_page() {
        let mut rt = JsRuntime::new(
            parse_html(r#"<div id="box" style="position:fixed; height:1100px; width:700px"></div>"#),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        let id = rt.doc.get_element_by_id("box").unwrap();
        rt.view.begin_tick();
        rt.flush_element_layout(id);
        rt.view.layout_cost = Duration::from_millis(240);
        rt.view.pending_measurements = 0;
        let result = rt.eval_script(r#"
            var box = document.getElementById("box");
            box.style.maxHeight = "748px";
            var height = parseFloat(getComputedStyle(box).height);
            box.style.top = (748 - height) / 2 + "px";
            [height, box.getBoundingClientRect().top].join();
        "#).unwrap();
        assert_eq!(rt.val_to_string(&result), "748,0");
        assert_eq!(rt.view.positioned_measurements, 0);
    }

    #[test]
    fn inherited_size_remains_measurable_after_expensive_layout() {
        let mut rt = JsRuntime::new(
            parse_html(
                r#"<div id="outer" style="--panel:160px"><div><div id="video" style="width:var(--panel);height:100px"></div></div></div>"#,
            ),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        let outer = rt.doc.get_element_by_id("outer").unwrap();
        let video = rt.doc.get_element_by_id("video").unwrap();
        assert_eq!(rt.view.pending_measurements, 3);
        rt.flush_element_layout(video);
        assert_eq!(rt.view.boxes[&video].client_width, 160.);
        rt.view.layout_cost = Duration::from_millis(200);
        rt.doc.set_attribute(outer, "style", "--panel:315px");
        rt.flush_element_layout(video);
        assert_eq!(rt.view.boxes[&video].client_width, 315.);
        assert_eq!(rt.view.pending_measurements, 2);
        rt.flush_element_layout(video);
        assert_eq!(rt.view.pending_measurements, 2);
        rt.view.begin_tick();
        assert_eq!(rt.view.pending_measurements, 3);
        assert_eq!(rt.view.layout_cost, Duration::ZERO);
    }

    #[test]
    fn get_computed_style_resolves_lazily_inside_display_none_and_datalist() {
        let mut html = String::from(
            r#"<style>
                #dl { color: rgb(20, 120, 200); font-size: 18px; --tag-bg: rgb(250, 240, 10); }
                #dl option.hi { background-color: var(--tag-bg); font-weight: 700; }
                #hidden-wrap { display: none; color: rgb(15, 160, 80); font-size: 24px; }
                #hidden-child { margin-left: 12px; }
            </style><datalist id="dl">"#,
        );
        for i in 0..300 {
            let cls = if i == 7 { " class=\"hi\" id=\"opt7\"" } else { "" };
            html.push_str(&format!("<option{cls}>Item {i}</option>"));
        }
        html.push_str(
            r#"</datalist><div id="hidden-wrap"><span id="hidden-child">Secret</span></div>"#,
        );
        let mut rt = JsRuntime::new(
            parse_html(&html),
            Url::parse("https://layout.example/").unwrap(),
            HttpClient::new(),
        );
        rt.flush_layout();
        assert!(
            rt.view.styles.len() < 30,
            "display:none / datalist descendants must not bloat styles map, got {}",
            rt.view.styles.len()
        );
        let res = rt
            .eval_script(
                r#"
                var dl = getComputedStyle(document.getElementById('dl'));
                var opt = getComputedStyle(document.getElementById('opt7'));
                var child = getComputedStyle(document.getElementById('hidden-child'));
                [
                    dl.display,
                    opt.color,
                    opt.fontSize,
                    opt.backgroundColor,
                    opt.fontWeight,
                    child.color,
                    child.fontSize,
                    child.marginLeft
                ].join('|')
                "#,
            )
            .unwrap();
        assert_eq!(
            rt.val_to_string(&res),
            "none|rgb(20, 120, 200)|18px|rgb(250, 240, 10)|700|rgb(15, 160, 80)|24px|12px"
        );
    }
}
