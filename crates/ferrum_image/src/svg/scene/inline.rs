//! Paint directly from DOM nodes. A sprite in a different inline SVG is
//! addressable only within the current document or shadow tree. Build an ID
//! index lazily on the first such reference, shared by this paint pass.
use super::*;
use ferrum_css::{ComputedStyle, Display};
use ferrum_html::{Document, Namespace, NodeId, NodeKind};
use std::collections::HashSet;
use std::rc::Rc;

/// Document-local inert sprite documents. The network layer is responsible
/// for same-origin checks, redirects, CSP, and response MIME validation.
#[derive(Clone, Default)]
pub struct SvgSprites {
    aliases: HashMap<String, Rc<str>>,
    requested: HashSet<Rc<str>>,
    documents: HashMap<Rc<str>, Rc<Scene>>,
    bytes: usize,
    nodes: usize,
}

impl SvgSprites {
    /// Each URL is downloaded once, even when many fragments reference it.
    pub fn register(&mut self, raw: &str, absolute: &str) -> bool {
        if raw.is_empty() || raw.len() > 4096 || absolute.len() > 8192
            || self.aliases.len() >= 1024 && !self.aliases.contains_key(raw)
        {
            return false;
        }
        if let Some(url) = self.requested.get(absolute) {
            self.aliases.insert(raw.to_owned(), Rc::clone(url));
            return false;
        }
        if self.requested.len() >= 64 {
            return false;
        }
        let url: Rc<str> = absolute.into();
        self.aliases.insert(raw.to_owned(), Rc::clone(&url));
        self.requested.insert(url)
    }

    /// Conservative byte footprint of cached sprite scenes for host page
    /// accounting. Parsed geometry can exceed the source XML size.
    pub fn storage_bytes(&self) -> usize {
        self.bytes
            .saturating_add(self.nodes.saturating_mul(256))
            .saturating_add(self.aliases.len().saturating_mul(64))
    }

    pub fn insert(&mut self, url: &str, bytes: &[u8]) -> bool {
        let Some(url) = self.requested.get(url) else { return false };
        if self.documents.contains_key(url) || bytes.len() > 2 << 20 || self.bytes + bytes.len() > 12 << 20 {
            return false;
        }
        let Ok(xml) = std::str::from_utf8(bytes) else { return false };
        let Ok(scene) = Scene::parse(xml, &[]) else { return false };
        if self.nodes + scene.nodes.len() > 65536 {
            return false;
        }
        self.bytes += bytes.len();
        self.nodes += scene.nodes.len();
        self.documents.insert(Rc::clone(url), Rc::new(scene));
        true
    }

    fn target(&self, href: &str) -> Option<(Rc<Scene>, usize)> {
        let (file, fragment) = href.split_once('#').unwrap_or((href, ""));
        let scene = self.documents.get(self.aliases.get(file)?)?;
        let index = if fragment.is_empty() { 0 } else { *scene.ids.get(fragment)? };
        Some((Rc::clone(scene), index))
    }
}

pub struct InlineSvg<'a> {
    doc: &'a Document,
    styles: &'a HashMap<NodeId, ComputedStyle>,
    indices: HashMap<NodeId, HashMap<&'a str, NodeId>>,
    sprites: Option<&'a SvgSprites>,
}

impl<'a> InlineSvg<'a> {
    pub fn new(doc: &'a Document, styles: &'a HashMap<NodeId, ComputedStyle>) -> Self {
        Self {
            doc,
            styles,
            indices: HashMap::new(),
            sprites: None,
        }
    }

    pub fn with_sprites(mut self, sprites: Option<&'a SvgSprites>) -> Self {
        self.sprites = sprites;
        self
    }

    pub fn image(
        &mut self,
        root: NodeId,
        w: u32,
        h: u32,
        current_color: [u8; 4],
    ) -> Option<RgbaImage> {
        self.image_for_viewport(root, w, h, current_color, (w as f32, h as f32))
    }

    fn build_scene(&mut self, root: NodeId, viewport: (f32, f32)) -> Option<Scene> {
        let mut builder = Builder {
            scene: Scene {
                nodes: Vec::new(),
                ids: HashMap::new(),
                external: HashMap::new(),
            },
            source: 16 << 20,
            attrs: 262144,
            visits: 262144,
        };
        builder.add(self.doc, self.styles, root, true)?;
        if builder.scene.nodes.first()?.name != "svg" {
            return None;
        }
        // With no viewBox the initial coordinates are CSS pixels, not
        // those of the default square used by an SVG image decoder.
        let first = &mut builder.scene.nodes[0];
        if first.attr("viewBox").is_none() && viewport.0 > 0. && viewport.1 > 0. {
            first.attrs.push(("width".into(), viewport.0.to_string()));
            first.attrs.push(("height".into(), viewport.1.to_string()));
        }
        let mut compared = HashSet::<NodeId>::new();
        let mut index = 0;
        let mut tree = None;
        let mut pending = Vec::new();
        while index < builder.scene.nodes.len() {
            let e = &builder.scene.nodes[index];
            if e.name == "use" && let Some(sprites) = self.sprites
                && let Some(target) = e.raw_href().and_then(|href| sprites.target(href))
            {
                builder.scene.external.insert(index, target);
            }
            for reference in [
                e.href(),
                e.link("fill"),
                e.link("stroke"),
                e.link("clip-path"),
                e.link("filter"),
                e.link("mask"),
            ]
            .into_iter()
            .flatten()
            {
                if reference.is_empty()
                    || reference.len() > 4096
                    || builder.scene.ids.contains_key(reference)
                {
                    continue;
                }
                let scope = *tree.get_or_insert_with(|| self.doc.tree_root(root));
                let ids = self.indices.entry(scope).or_insert_with(|| {
                    let mut ids = HashMap::new();
                    for id in self.doc.descendant_ids(scope) {
                        if let Some(el) = self.doc.as_element(id)
                            && el.namespace == Namespace::Svg
                            && let Some(key) = el.id.as_deref()
                        {
                            ids.entry(key).or_insert(id);
                        }
                    }
                    ids
                });
                if let Some(&id) = ids.get(reference)
                    && compared.len() < 256
                    && compared.insert(id)
                {
                    pending.push(id)
                }
            }
            index += 1;
            while let Some(node) = pending.pop() {
                if let Some(el) = self.doc.as_element(node)
                    && el
                        .id
                        .as_ref()
                        .is_some_and(|id| builder.scene.ids.contains_key(id))
                {
                    continue;
                }
                // Extra subtrees follow the root's end marker. They are dormant
                // except when reached via a reference during rasterization.
                builder.add(self.doc, self.styles, node, false)?;
            }
        }
        Some(builder.scene)
    }

    pub fn image_for_viewport(
        &mut self,
        root: NodeId,
        w: u32,
        h: u32,
        current_color: [u8; 4],
        viewport: (f32, f32),
    ) -> Option<RgbaImage> {
        let scene = self.build_scene(root, viewport)?;
        Some(rasterize(&scene, Some(w), Some(h), current_color))
    }

    /// Hit-tests child SVG elements inside inline `<svg>` `root` at content-box
    /// coordinates `(local_x, local_y)` in reverse paint order, respecting `viewBox`,
    /// `preserveAspectRatio`, `transform`, `clip-path`, and `pointer-events`.
    pub fn hit_test(
        &mut self,
        root: NodeId,
        content_w: f32,
        content_h: f32,
        local_x: f32,
        local_y: f32,
    ) -> Option<NodeId> {
        if content_w <= 0.0 || content_h <= 0.0 || !local_x.is_finite() || !local_y.is_finite() {
            return None;
        }
        let scene = self.build_scene(root, (content_w, content_h))?;
        scene.hit_test(content_w, content_h, local_x, local_y)
    }

    /// Collects all hit child SVG elements inside inline `<svg>` `root` at `(local_x, local_y)`
    /// in reverse paint order (frontmost first) for CSSOM `document.elementsFromPoint`.
    pub fn hit_test_all(
        &mut self,
        root: NodeId,
        content_w: f32,
        content_h: f32,
        local_x: f32,
        local_y: f32,
    ) -> Vec<NodeId> {
        if content_w <= 0.0 || content_h <= 0.0 || !local_x.is_finite() || !local_y.is_finite() {
            return Vec::new();
        }
        let Some(scene) = self.build_scene(root, (content_w, content_h)) else {
            return Vec::new();
        };
        scene.hit_test_all(content_w, content_h, local_x, local_y)
    }

    /// Resolves character start positions `(x, y)` in local SVG user space for `target`
    /// (`<text>` or `<tspan>` / `<a>` inside `<text>`) using the exact SVG text layout
    /// cursor (inherited `x`/`y`, `dx`/`dy`, preceding spans, `text-anchor`, and
    /// `display: none` / `display: contents` rules).
    pub fn text_char_positions(
        &mut self,
        target: NodeId,
        viewport: (f32, f32),
    ) -> Option<Vec<(f32, f32)>> {
        let mut text_node: Option<NodeId> = None;
        let mut svg_root: Option<NodeId> = None;
        let mut cur = Some(target);
        for _ in 0..64 {
            let Some(id) = cur else { break };
            if let Some(el) = self.doc.as_element(id)
                && el.namespace == Namespace::Svg
            {
                if text_node.is_none() && el.tag_name == "text" {
                    text_node = Some(id);
                }
                if el.tag_name == "svg" {
                    svg_root = Some(id);
                }
            }
            cur = self.doc.nodes.get(id.0).and_then(|n| n.parent);
        }
        let (text_node, svg_root) = (text_node?, svg_root?);
        let scene = self.build_scene(svg_root, viewport)?;
        let root_el = scene.nodes.first()?;
        let vb = geometry::view_box(root_el);
        let init_w = viewport.0.max(1.0);
        let init_h = viewport.1.max(1.0);
        let initial = vb.unwrap_or([0.0, 0.0, init_w, init_h]);
        let w = root_el.length("width", initial[2], initial[2]).max(1.0);
        let h = root_el.length("height", initial[3], initial[3]).max(1.0);
        let rect = vb.unwrap_or([0.0, 0.0, w, h]);
        let mut base = SvgStyle::default();
        base.viewport = (rect[2], rect[3]);

        // Walk the scene tree from root to `text_node`, inheriting styles and enforcing
        // `display: none` and CSS Display 3 Appendix B `display: contents` suppression.
        fn find_text_state(
            scene: &Scene,
            id: usize,
            parent: &SvgStyle,
            text_dom: NodeId,
        ) -> Option<(usize, SvgStyle)> {
            let e = &scene.nodes[id];
            if hit::is_display_none(e) {
                return None;
            }
            let mut state = apply_style_attrs(parent, &e.attrs, &e.css);
            let is_contents = hit::is_display_contents(e);
            if is_contents {
                if !hit::is_contents_unboxable(e, id) {
                    return None;
                }
                state.opacity = 1.0;
                state.transform = parent.transform;
            } else if e.name == "svg" && id != 0 {
                let (vw, vh) = state.viewport;
                let (nw, nh) = (e.length("width", vw, vw), e.length("height", vh, vh));
                if nw <= 0.0 || nh <= 0.0 {
                    return None;
                }
                let vb = geometry::view_box(e).unwrap_or([0.0, 0.0, nw, nh]);
                state.viewport = (vb[2], vb[3]);
            }
            if e.dom_id == Some(text_dom) {
                return Some((id, state));
            }
            for child in scene.children(id) {
                if let Some(found) = find_text_state(scene, child, &state, text_dom) {
                    return Some(found);
                }
            }
            None
        }

        let Some((text_scene_id, text_state)) = find_text_state(&scene, 0, &base, text_node) else {
            return Some(Vec::new());
        };
        let mut budget = Budget::new();
        Some(scene.text_char_positions(text_scene_id, &text_state, self.doc, target, &mut budget))
    }
}

struct Builder {
    scene: Scene,
    source: usize,
    attrs: usize,
    visits: usize,
}
impl Builder {
    fn add(
        &mut self,
        doc: &Document,
        styles: &HashMap<NodeId, ComputedStyle>,
        root: NodeId,
        inline: bool,
    ) -> Option<()> {
        let mut stack: Vec<(NodeId, usize)> = Vec::new();
        for id in std::iter::once(root).chain(doc.descendant_ids(root)) {
            self.visits = self.visits.checked_sub(1)?;
            let index = self.scene.nodes.len();
            while stack
                .last()
                .is_some_and(|&(p, _)| Some(p) != doc.nodes[id.0].parent)
            {
                let (_, i) = stack.pop()?;
                self.scene.nodes[i].end = index;
            }
            let Some(el) = doc.as_element(id) else {
                if let NodeKind::Text(content) = &doc.nodes[id.0].kind
                    && !content.is_empty()
                    && stack.last().is_some_and(|&(_, pi)| {
                        matches!(self.scene.nodes[pi].name.as_str(), "text" | "tspan")
                    })
                {
                    if index >= 65536 || content.len() > (4 << 20) {
                        return None;
                    }
                    self.source = self.source.checked_sub(content.len())?;
                    self.scene.nodes.push(Element {
                        dom_id: None,
                        name: String::from("#text"),
                        attrs: Vec::new(),
                        text: content.clone(),
                        css: Presentation::default(),
                        cost: content.len(),
                        end: index + 1,
                    });
                }
                continue;
            };
            if index >= 65536 || stack.len() >= 256 || el.attributes.len() > 1024 {
                return None;
            }
            let cost = el.tag_name.len()
                + el.attributes
                    .iter()
                    .map(|(a, v)| a.len() + v.len() + 1)
                    .sum::<usize>()
                + 1;
            if cost > 4 << 20 {
                return None;
            }
            self.source = self.source.checked_sub(cost)?;
            let mut attrs = el.attributes.clone();
            inline_declarations(&mut attrs);
            self.attrs = self.attrs.checked_sub(attrs.len())?;
            if let Some(key) = &el.id {
                self.scene.ids.entry(key.clone()).or_insert(index);
            }
            let css = styles
                .get(&id)
                .map(|st| Presentation {
                    color: Some(st.color.to_rgba_array()),
                    fill: st.fill.rgba(st.color),
                    stroke: st.stroke.rgba(st.color),
                    inline_root: inline && id == root,
                    box_style: Some(st.clone()),
                    hidden: st.display == Display::None || st.visibility_hidden,
                })
                .unwrap_or_default();
            self.scene.nodes.push(Element {
                dom_id: Some(id),
                name: el.tag_name.to_ascii_lowercase(),
                attrs,
                text: String::new(),
                css,
                cost,
                end: index + 1,
            });
            stack.push((id, index));
        }
        let end = self.scene.nodes.len();
        for (_, index) in stack {
            self.scene.nodes[index].end = end;
        }
        Some(())
    }
}
