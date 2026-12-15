//! Synchronous layout reads share the stylesheet cache and layout code used
//! by the painter. Invalidation is tied to the document mutation generation.
use super::{BoxMetrics, View};
use crate::JsRuntime;
use ferrum_css::{ComputedStyle, InteractionState, MediaViewport, Stylesheet, parse_stylesheet};
use ferrum_html::{Document, NodeId};
use ferrum_layout::{
    LayoutContext, LayoutNode, LayoutTree, build_layout_tree, measure_text_control,
};
use ferrum_render::FontSystem;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct StyleSources {
    pub inline: HashMap<NodeId, (String, Rc<Stylesheet>)>,
    pub external: Vec<(usize, Rc<Stylesheet>)>,
    pub interaction: InteractionState,
    adopted: HashMap<(NodeId, Option<NodeId>), (String, Rc<Stylesheet>)>,
}
impl StyleSources {
    pub fn collect(
        &mut self,
        doc: &Document,
        scripting: bool,
        csp: Option<&ferrum_net::CspPolicy>,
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
                let text = doc.text_content(nid);
                if text.trim().is_empty()
                    || csp.is_some_and(|p| !p.allows_style_source(el.get_attr("nonce"), &text))
                {
                    continue;
                }
                let sheet = old_inline
                    .remove(&nid)
                    .filter(|(prev, sheet)| *prev == text && sheet.scope == scope)
                    .map(|(_, sheet)| sheet)
                    .unwrap_or_else(|| {
                        let mut sheet = parse_stylesheet(&text);
                        sheet.scope = scope;
                        Rc::new(sheet)
                    });
                self.inline.insert(nid, (text, Rc::clone(&sheet)));
                // @imports precede the enclosing sheet's declarations.
                combined_sheets.extend(sheet.imports.iter().filter_map(|href| external(href)));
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
            let text = doc.text_content(style_nid);
            if text.trim().is_empty() {
                continue;
            }
            let key = (style_nid, scope);
            let sheet = old_adopted
                .remove(&key)
                .filter(|(prev, sheet)| *prev == text && sheet.scope == scope)
                .map(|(_, sheet)| sheet)
                .or_else(|| {
                    self.adopted
                        .get(&key)
                        .filter(|(prev, sheet)| *prev == text && sheet.scope == scope)
                        .map(|(_, sheet)| Rc::clone(sheet))
                })
                .unwrap_or_else(|| {
                    let mut sheet = parse_stylesheet(&text);
                    sheet.scope = scope;
                    Rc::new(sheet)
                });
            self.adopted.insert(key, (text, Rc::clone(&sheet)));
            combined_sheets.push(sheet);
        }
        combined_sheets
    }
}
fn visit(view: &mut View, doc: &Document, node: &LayoutNode, fonts: &mut FontSystem) -> (f32, f32) {
    let bb = node.dims.border_box();
    let client = node.dims.padding_box();
    let mut right = client.x + client.width;
    let mut bottom = client.bottom();
    for run in &node.text_runs {
        right = right.max(run.rect.x + run.rect.width);
        bottom = bottom.max(run.rect.bottom());
    }
    for c in &node.children {
        let (r, b) = visit(view, doc, c, fonts);
        if !c.is_fixed {
            right = right.max(r);
            bottom = bottom.max(b);
        }
    }
    if let Some(id) = node.dom_node {
        let mut m = BoxMetrics {
            content_width: node.dims.content.width,
            content_height: node.dims.content.height,
            client_width: client.width,
            client_height: client.height,
            left: node.dims.border.left,
            top: node.dims.border.top,
            scroll_width: (right - client.x).max(client.width),
            scroll_height: (bottom - client.y).max(client.height),
        };
        if let Some(e) = doc.as_element(id)
            && e.tag_name == "textarea"
        {
            let (w, h) = measure_text_control(fonts, node, e);
            let pad = node.dims.padding;
            m.scroll_height = m.scroll_height.max(h + pad.top + pad.bottom);
            m.scroll_width = m.scroll_width.max(w + pad.left + pad.right);
        }
        view.boxes.insert(id, m);
    }
    if node.style.overflow_hidden || node.style.overflow_y_scrollable {
        (bb.x + bb.width, bb.bottom())
    } else {
        (right.max(bb.x + bb.width), bottom.max(bb.bottom()))
    }
}

impl View {
    pub fn invalidate(&mut self) {
        self.generation = None;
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
            && self.generation == Some(doc.dirty_generation)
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
        self.prepared = false;
        self.observers.dirty = true;
        self.styles = styles;
        self.boxes.clear();
        let (right, _) = visit(self, doc, &tree.root, fonts);
        self.content_size = (right, tree.content_height);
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
            let tree = build_layout_tree(LayoutContext {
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

    pub(crate) fn flush_element_layout(&mut self, id: NodeId) {
        if self.view.generation == Some(self.doc.dirty_generation) {
            return;
        }
        if !crate::web_apis::is_connected_to_main_doc(&self.doc, id) {
            self.view.boxes.remove(&id);
            self.node_bounds.remove(&id);
            return;
        }
        self.reflow(Some(id), false);
    }

    pub(crate) fn flush_layout(&mut self) {
        self.reflow(None, false);
    }

    pub(crate) fn pending_layout(&self) -> bool {
        self.view.generation != Some(self.doc.dirty_generation)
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

    fn reflow(&mut self, target: Option<NodeId>, rendering: bool) {
        if self.view.generation == Some(self.doc.dirty_generation)
            || ferrum_platform::stack_is_low()
        {
            return;
        }
        // A script may interleave mutations and geometry reads in a loop.
        // Bound forced reflows per event turn. The next paint always
        // publishes the final layout, independent of this budget.
        if !rendering && self.view.layout_cost >= Duration::from_millis(60) {
            let Some(id) = target.filter(|_| self.view.pending_measurements > 0) else {
                return;
            };
            // A class, inline style or inherited custom property on a parent
            // can resize its descendants even if their own attributes did not
            // change. Reserve a few forced reads for these and new boxes.
            if self.node_bounds.contains_key(&id) && !self.restyled_since_layout(id) {
                return;
            }
            self.view.pending_measurements -= 1;
        }
        let started = Instant::now();
        let sheets =
            self.view
                .sources
                .collect(&self.doc, self.scripting_enabled, self.csp.as_ref());
        let vp = MediaViewport {
            width: self.viewport_size.0.max(120.),
            height: self.viewport_size.1.max(120.),
            dark_mode: self.dark_mode,
            reduced_motion: self.reduced_motion,
        };
        self.view.sources.interaction.focused = self.focused_node;
        let mut styles =
            self.view
                .cascade
                .compute(&self.doc, &sheets, vp, &self.view.sources.interaction);
        self.sample_animations(&mut styles, &sheets);
        ferrum_layout::resolve_line_heights(&mut styles,&mut self.fonts);
        let mut styles = Rc::new(styles);
        let tree = self.layout_with_containers(&mut styles, &sheets, vp, None);
        self.view.capture(
            &self.doc,
            &mut self.node_bounds,
            &tree,
            styles,
            &mut self.fonts,
        );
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
}
