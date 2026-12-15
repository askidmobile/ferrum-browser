//! Paint directly from DOM nodes. A sprite in a different inline SVG is
//! addressable only within the current document or shadow tree. Build an ID
//! index lazily on the first such reference, shared by this paint pass.
use super::*;
use ferrum_css::{ComputedStyle, Display};
use ferrum_html::{Document, Namespace, NodeId, NodeKind};
use std::collections::HashSet;

pub struct InlineSvg<'a> {
    doc: &'a Document,
    styles: &'a HashMap<NodeId, ComputedStyle>,
    indices: HashMap<NodeId, HashMap<&'a str, NodeId>>,
}

impl<'a> InlineSvg<'a> {
    pub fn new(doc: &'a Document, styles: &'a HashMap<NodeId, ComputedStyle>) -> Self {
        Self {
            doc,
            styles,
            indices: HashMap::new(),
        }
    }

    pub fn image(
        &mut self,
        root: NodeId,
        w: u32,
        h: u32,
        current_color: [u8; 4],
    ) -> Option<RgbaImage> {
        let mut builder = Builder {
            scene: Scene {
                nodes: Vec::new(),
                ids: HashMap::new(),
            },
            source: 16 << 20,
            attrs: 262144,
            visits: 262144,
        };
        builder.add(self.doc, self.styles, root, true)?;
        if builder.scene.nodes.first()?.name != "svg" {
            return None;
        }
        let mut compared = HashSet::<NodeId>::new();
        let mut index = 0;
        let mut tree = None;
        let mut pending = Vec::new();
        while index < builder.scene.nodes.len() {
            let e = &builder.scene.nodes[index];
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
        Some(rasterize(&builder.scene, Some(w), Some(h), current_color))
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
