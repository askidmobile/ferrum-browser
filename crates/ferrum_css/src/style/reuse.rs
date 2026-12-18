//! Retain the unanimated cascade, separately from the sampled styles seen
//! by script and layout. No global keys or pointers into a previous document.
use super::{
    RuleIndex, cascade, compute_node,
    filter::{Filter, Relation},
    ua_stylesheet,
};
use crate::selector::{Combinator, ComplexSelector, CompoundSelector, PseudoClass, Specificity};
use crate::{
    BoxSizing, ComputedStyle, Display, InteractionState, IntrinsicSize, LengthVal, MediaViewport,
    ObjectFit, Position, Stylesheet,
};
use ferrum_html::{Document, ElementData, Namespace, NodeId, NodeKind};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

#[derive(Default)]
struct HoverIndex {
    any_hover: bool,
    has_hover: bool,
    /// Subject filters for compounds with `:hover` followed by `+` (next sibling).
    sibling_next: Vec<Filter>,
    /// Subject filters for compounds with `:hover` followed by `~` (or chained `+`).
    sibling_subsequent: Vec<Filter>,
    /// Subject filters for compounds with `:hover` that can affect descendants
    /// (via ` ` / `>` combinators or `--*` custom property declarations).
    ancestor_or_vars: Vec<Filter>,
}

impl HoverIndex {
    fn build(sheets: &[&Stylesheet], viewport: MediaViewport) -> Self {
        let mut idx = Self::default();
        let mut media = HashMap::new();
        for sheet in sheets {
            for rule in &sheet.rules {
                if let Some(cond) = &rule.media_condition
                    && !*media
                        .entry(cond)
                        .or_insert_with(|| crate::parser::matches_media_query(cond, viewport))
                {
                    continue;
                }
                let declares_var = rule
                    .declarations
                    .iter()
                    .any(|d| d.property.starts_with("--"));
                for sel in &rule.selectors {
                    idx.visit_complex(sel, declares_var);
                }
            }
        }
        idx
    }

    fn compound_filter(part: &CompoundSelector) -> Filter {
        let single = ComplexSelector {
            parts: vec![part.clone()],
            combinators: Vec::new(),
            pseudo_element: None,
            specificity: Specificity::default(),
        };
        Filter::selector(&single)
    }

    fn compound_has_hover(part: &CompoundSelector) -> bool {
        part.pseudos.iter().any(Self::pseudo_has_hover)
    }

    fn pseudo_has_hover(ps: &PseudoClass) -> bool {
        match ps {
            PseudoClass::Hover => true,
            PseudoClass::Not(list)
            | PseudoClass::Is(list)
            | PseudoClass::Where(list)
            | PseudoClass::Host(list)
            | PseudoClass::HostContext(list)
            | PseudoClass::Slotted(list) => list.iter().any(Self::complex_has_hover),
            PseudoClass::Has(rel) => rel.iter().any(|r| Self::complex_has_hover(&r.selector)),
            _ => false,
        }
    }

    fn complex_has_hover(sel: &ComplexSelector) -> bool {
        sel.parts.iter().any(Self::compound_has_hover)
    }

    fn push_unique(list: &mut Vec<Filter>, f: Filter) {
        if !list.iter().any(|e| {
            // Check exact subject match via mutual permits.
            e.permits(f) && f.permits(*e)
        }) {
            list.push(f);
        }
    }

    fn visit_complex(&mut self, sel: &ComplexSelector, declares_var: bool) {
        for (i, part) in sel.parts.iter().enumerate() {
            for ps in &part.pseudos {
                match ps {
                    PseudoClass::Has(rel) => {
                        if rel.iter().any(|r| Self::complex_has_hover(&r.selector)) {
                            self.any_hover = true;
                            self.has_hover = true;
                        }
                    }
                    PseudoClass::Not(list)
                    | PseudoClass::Is(list)
                    | PseudoClass::Where(list)
                    | PseudoClass::Host(list)
                    | PseudoClass::HostContext(list)
                    | PseudoClass::Slotted(list) => {
                        for sub in list {
                            self.visit_complex(sub, declares_var);
                        }
                    }
                    _ => {}
                }
            }
            if !Self::compound_has_hover(part) {
                continue;
            }
            self.any_hover = true;
            let filter = Self::compound_filter(part);
            if i + 1 < sel.parts.len() {
                match sel.combinators[i] {
                    Combinator::NextSibling => {
                        let tail = &sel.combinators[i + 1..];
                        let spans_multiple = tail.iter().any(|c| {
                            matches!(c, Combinator::NextSibling | Combinator::SubsequentSibling)
                        });
                        if spans_multiple {
                            Self::push_unique(&mut self.sibling_subsequent, filter);
                        } else {
                            Self::push_unique(&mut self.sibling_next, filter);
                        }
                    }
                    Combinator::SubsequentSibling => {
                        Self::push_unique(&mut self.sibling_subsequent, filter);
                    }
                    Combinator::Child | Combinator::Descendant => {
                        Self::push_unique(&mut self.ancestor_or_vars, filter);
                    }
                }
            } else if declares_var {
                Self::push_unique(&mut self.ancestor_or_vars, filter);
            }
        }
    }
}

#[derive(Default)]
pub struct StyleCache {
    sheets: Vec<Rc<Stylesheet>>,
    viewport: Option<(f32, f32, bool, bool)>,
    index: RuleIndex,
    hover: HoverIndex,
    nodes: Elements,
    sizes: crate::container::Sizes,
}

impl StyleCache {
    /// Store only content sizes. A changed measurement can affect non-local
    /// descendants, aliases of custom properties, and pseudo elements.
    pub fn update_sizes(&mut self, sizes: crate::container::Sizes) -> bool {
        if self.sizes == sizes {return false}
        self.sizes = sizes;
        self.nodes = Elements::default();
        true
    }
    pub fn has_sizes(&self) -> bool { !self.sizes.is_empty() }

    pub fn covers(&self, sheets: &[Rc<Stylesheet>], viewport: MediaViewport) -> bool {
        self.viewport == Some((viewport.width, viewport.height, viewport.dark_mode, viewport.reduced_motion))
            && self.sheets.len() == sheets.len()
            && self
                .sheets
                .iter()
                .zip(sheets)
                .all(|(a, b)| Rc::ptr_eq(a, b))
    }

    /// Keep rule numbers valid by retaining the exact ordered immutable sheets.
    /// A changed sheet identity or media environment invalidates the table.
    pub fn compute(
        &mut self,
        doc: &Document,
        author: &[Rc<Stylesheet>],
        viewport: MediaViewport,
        interaction: &InteractionState,
    ) -> HashMap<NodeId, ComputedStyle> {
        let sheets: Vec<_> = std::iter::once(ua_stylesheet())
            .chain(author.iter().map(Rc::as_ref))
            .collect();
        let key = (viewport.width, viewport.height, viewport.dark_mode, viewport.reduced_motion);
        if !self.covers(author, viewport) {
            self.index = RuleIndex::build(&sheets, viewport);
            self.hover = HoverIndex::build(&sheets, viewport);
            self.sheets = author.to_vec();
            self.viewport = Some(key);
            self.nodes = Elements::default();
        }
        // Shadow hosts, shadow-scoped nodes, and slotted light-DOM children
        // always recompute fresh (never_reuse), while pure light-DOM subtrees
        // safely reuse cached styles even when the document has shadow roots.
        let cache = if doc.nodes.len() <= 131072
            && self.index.relational.len() <= 128
            && self.nodes.prepare(doc, interaction, &self.index.relational)
        {
            Some(&mut self.nodes)
        } else {
            self.nodes = Elements::default();
            None
        };
        cascade(
            doc,
            doc.root(),
            &sheets,
            &self.index,
            viewport,
            interaction,
            cache,
            &self.sizes,
        )
    }

    /// Fast O(|changed_path|) localized style recomputation when ONLY
    /// `interaction.hovered` changed (unchanged DOM, stylesheets, viewport,
    /// container sizes, focus/active/visited).
    ///
    /// Returns `Some(updated_nodes)` containing only the recomputed nodes (typically
    /// 2-20 nodes instead of 15,000+ on Wikipedia), or `None` when a full `compute()`
    /// fallback is required (e.g. `:has(:hover)`, shadow DOM, container sizes, or
    /// uncached state).
    pub fn compute_hover_delta(
        &mut self,
        doc: &Document,
        author: &[Rc<Stylesheet>],
        viewport: MediaViewport,
        interaction: &InteractionState,
        changed_nodes: &[NodeId],
        current_styles: &HashMap<NodeId, ComputedStyle>,
    ) -> Option<HashMap<NodeId, ComputedStyle>> {
        if !self.covers(author, viewport)
            || self.nodes.entries.is_empty()
            || doc.has_shadow_trees()
            || self.has_sizes()
            || self.hover.has_hover
        {
            return None;
        }
        if changed_nodes.is_empty() {
            return Some(HashMap::new());
        }
        let root_html = doc.document_element()?;
        let mut root_font_size = current_styles.get(&root_html)?.font_size.max(1.0);
        // Validate every changed node exists in our live cache before doing local work.
        for &id in changed_nodes {
            if !self.nodes.entries.contains_key(&id) || !current_styles.contains_key(&id) {
                return None;
            }
            if doc.as_element(id).is_none() {
                return None;
            }
        }
        if !self.hover.any_hover {
            for &id in changed_nodes {
                if let Some(entry) = self.nodes.entries.get_mut(&id) {
                    entry.state.flags[8] = interaction.hovered.contains(&id);
                }
            }
            return Some(HashMap::new());
        }

        let changed_set: HashSet<NodeId> = changed_nodes.iter().copied().collect();
        let mut work_roots: Vec<NodeId> = Vec::with_capacity(changed_nodes.len() * 2);
        let mut work_seen: HashSet<NodeId> = HashSet::with_capacity(changed_nodes.len() * 2);
        let mut push_root = |id: NodeId| {
            if work_seen.insert(id) {
                work_roots.push(id);
            }
        };

        for &id in changed_nodes {
            push_root(id);
            if self.hover.sibling_next.is_empty() && self.hover.sibling_subsequent.is_empty() {
                continue;
            }
            let el = doc.as_element(id)?;
            let ef = Filter::element(Filter::default(), el);
            let match_subseq = self
                .hover
                .sibling_subsequent
                .iter()
                .any(|f| ef.permits(*f));
            if match_subseq {
                let mut cur = doc.nodes[id.0].next_sibling;
                let mut added = 0usize;
                while let Some(sib) = cur {
                    if doc.as_element(sib).is_some() {
                        if added >= 256 {
                            return None;
                        }
                        push_root(sib);
                        added += 1;
                    }
                    cur = doc.nodes[sib.0].next_sibling;
                }
            } else if self.hover.sibling_next.iter().any(|f| ef.permits(*f)) {
                let mut cur = doc.nodes[id.0].next_sibling;
                while let Some(sib) = cur {
                    if doc.as_element(sib).is_some() {
                        push_root(sib);
                        break;
                    }
                    cur = doc.nodes[sib.0].next_sibling;
                }
            }
        }

        // Order roots shallowest-first so ancestor recomputation precedes descendants.
        let depth_of = |mut n: NodeId| -> usize {
            let mut d = 0usize;
            while let Some(p) = doc.nodes[n.0].parent {
                d += 1;
                n = p;
                if d > 512 {
                    break;
                }
            }
            d
        };
        work_roots.sort_by_key(|&id| depth_of(id));

        let sheets: Vec<_> = std::iter::once(ua_stylesheet())
            .chain(author.iter().map(Rc::as_ref))
            .collect();
        let root_default = ComputedStyle::default();
        let containers = crate::container::Context::new(&self.sizes, viewport);
        let mut cand_buf = Vec::with_capacity(64);
        let mut updated: HashMap<NodeId, ComputedStyle> = HashMap::with_capacity(work_roots.len() * 2);
        let mut visited: HashSet<NodeId> = HashSet::with_capacity(work_roots.len() * 2);

        for root_id in work_roots {
            if visited.contains(&root_id) {
                continue;
            }
            // Build ancestor filter chain from <html> down to parent(root_id).
            let mut chain: Vec<NodeId> = Vec::with_capacity(16);
            let mut cur = doc.nodes[root_id.0].parent;
            while let Some(p) = cur {
                if doc.as_element(p).is_some() {
                    chain.push(p);
                }
                if p == root_html {
                    break;
                }
                cur = doc.nodes[p.0].parent;
            }
            chain.reverse();

            let mut anc_filter = Filter::default();
            let mut parent_items = false;
            for &anc in &chain {
                if let Some(el) = doc.as_element(anc) {
                    anc_filter = Filter::element(anc_filter, el);
                }
                let st = updated
                    .get(&anc)
                    .or_else(|| current_styles.get(&anc))?;
                parent_items = matches!(
                    st.display,
                    Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
                ) || (parent_items && st.display == Display::Contents);
            }
            let parent_id = chain.last().copied();
            let start_depth = chain.len();

            let mut stack = vec![(root_id, parent_id, start_depth, parent_items, anc_filter, false)];
            while let Some((node, parent, depth, item, ancestor_filter, force_descend)) = stack.pop() {
                if !visited.insert(node) {
                    continue;
                }
                let Some(el) = doc.as_element(node) else {
                    continue;
                };
                let filter = Filter::element(ancestor_filter, el);
                let inherited = parent
                    .and_then(|id| updated.get(&id).or_else(|| current_styles.get(&id)))
                    .unwrap_or(&root_default);
                let mut style = compute_node(
                    doc,
                    node,
                    inherited,
                    &mut root_font_size,
                    node == root_html,
                    &self.index,
                    viewport,
                    interaction,
                    filter,
                    &mut cand_buf,
                    &sheets,
                    &containers,
                );
                if node != root_html && doc.fullscreen.contains(&node) {
                    style.position = Position::Fixed;
                    style.box_sizing = BoxSizing::BorderBox;
                    style.transforms = Default::default();
                    style.margin_left = LengthVal::zero();
                    style.margin_right = LengthVal::zero();
                    style.margin_top = LengthVal::zero();
                    style.margin_bottom = LengthVal::zero();
                    style.left = LengthVal::zero();
                    style.right = LengthVal::zero();
                    style.top = LengthVal::zero();
                    style.bottom = LengthVal::zero();
                    style.width = LengthVal::Px(viewport.width);
                    style.height = LengthVal::Px(viewport.height);
                    style.width_intrinsic = IntrinsicSize::None;
                    style.min_width_intrinsic = IntrinsicSize::None;
                    style.max_width_intrinsic = IntrinsicSize::None;
                    style.height_intrinsic = IntrinsicSize::None;
                    style.min_width = LengthVal::zero();
                    style.min_height = LengthVal::zero();
                    style.max_width = LengthVal::None;
                    style.max_height = LengthVal::None;
                    if style.object_fit == ObjectFit::Fill {
                        style.object_fit = ObjectFit::Contain;
                    }
                }
                if item || doc.fullscreen.contains(&node) {
                    style.display = match style.display {
                        Display::Inline | Display::InlineBlock => Display::Block,
                        Display::InlineFlex => Display::Flex,
                        Display::InlineGrid => Display::Grid,
                        other => other,
                    };
                }
                let old_opt = current_styles.get(&node);
                if node == root_html
                    && old_opt.is_some_and(|o| (o.font_size - style.font_size).abs() > 1e-4)
                {
                    // Root `rem` unit changed; fall back to full document cascade.
                    return None;
                }
                let own_differs = old_opt.is_none_or(|o| hover_style_differs(o, &style));
                let node_matches_anc_hover = changed_set.contains(&node)
                    && !self.hover.ancestor_or_vars.is_empty()
                    && {
                        let ef = Filter::element(Filter::default(), el);
                        self.hover.ancestor_or_vars.iter().any(|f| ef.permits(*f))
                    };
                let next_force = force_descend || node_matches_anc_hover;
                let items = matches!(
                    style.display,
                    Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
                ) || (item && style.display == Display::Contents);
                let descend = next_force || own_differs;
                updated.insert(node, style);
                if descend && depth < 512 {
                    if updated.len() > 2048 {
                        // Huge subtree hover (e.g. body:hover changing color); fall back cleanly.
                        return None;
                    }
                    let mut children = doc.flat_elements(node);
                    children.reverse();
                    for child in children {
                        stack.push((child, Some(node), depth + 1, items, filter, next_force));
                    }
                }
            }
        }

        // Atomic commit into `self.nodes.entries` now that localized recompute succeeded.
        for (&id, st) in &updated {
            if let Some(entry) = self.nodes.entries.get_mut(&id) {
                entry.state.flags[8] = interaction.hovered.contains(&id);
                if !entry.never_reuse {
                    entry.style = Some(st.clone());
                    entry.invalid = false;
                }
            }
        }
        for &id in changed_nodes {
            if let Some(entry) = self.nodes.entries.get_mut(&id) {
                entry.state.flags[8] = interaction.hovered.contains(&id);
            }
        }

        Some(updated)
    }
}

/// Conservative equality check between an old and freshly computed `ComputedStyle`
/// during localized `:hover` recomputation. Returns `true` if ANY inherited, layout,
/// stacking, animation, or visual property differs.
fn hover_style_differs(old: &ComputedStyle, new: &ComputedStyle) -> bool {
    if Rc::ptr_eq(&old.0, &new.0) {
        return false;
    }
    old.display != new.display
        || old.box_sizing != new.box_sizing
        || old.position != new.position
        || old.top != new.top
        || old.right != new.right
        || old.bottom != new.bottom
        || old.left != new.left
        || old.z_index != new.z_index
        || old.has_z_index != new.has_z_index
        || old.transforms != new.transforms
        || old.motion != new.motion
        || old.stacking_context_flags() != new.stacking_context_flags()
        || old.float != new.float
        || old.clear != new.clear
        || old.width != new.width
        || old.min_width != new.min_width
        || old.max_width != new.max_width
        || old.height != new.height
        || old.min_height != new.min_height
        || old.max_height != new.max_height
        || old.margin_top != new.margin_top
        || old.margin_right != new.margin_right
        || old.margin_bottom != new.margin_bottom
        || old.margin_left != new.margin_left
        || old.padding_top != new.padding_top
        || old.padding_right != new.padding_right
        || old.padding_bottom != new.padding_bottom
        || old.padding_left != new.padding_left
        || old.border_top_width != new.border_top_width
        || old.border_right_width != new.border_right_width
        || old.border_bottom_width != new.border_bottom_width
        || old.border_left_width != new.border_left_width
        || old.border_top_color != new.border_top_color
        || old.border_right_color != new.border_right_color
        || old.border_bottom_color != new.border_bottom_color
        || old.border_left_color != new.border_left_color
        || old.border_radius != new.border_radius
        || old.border_radius_len != new.border_radius_len
        || old.color != new.color
        || old.background_color != new.background_color
        || old.background_image_url != new.background_image_url
        || old.background_pattern != new.background_pattern
        || old.background_pos_x != new.background_pos_x
        || old.background_pos_y != new.background_pos_y
        || old.background_layers.len() != new.background_layers.len()
        || old.background_layers.iter().zip(&new.background_layers).any(|(a, b)| {
            a.pattern != b.pattern || a.pos_x != b.pos_x || a.pos_y != b.pos_y
        })
        || !match (&old.background_gradient, &new.background_gradient) {
            (None, None) => true,
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
        || old.fill != new.fill
        || old.stroke != new.stroke
        || old.vector != new.vector
        || old.opacity != new.opacity
        || old.filters != new.filters
        || old.visibility_hidden != new.visibility_hidden
        || old.overflow_x != new.overflow_x
        || old.overflow_y != new.overflow_y
        || old.font_family != new.font_family
        || old.font_size != new.font_size
        || old.font_weight != new.font_weight
        || old.font_features != new.font_features
        || old.italic != new.italic
        || (!(old.has_normal_line_height() && new.has_normal_line_height())
            && old.line_height != new.line_height)
        || old.letter_spacing != new.letter_spacing
        || old.text_align != new.text_align
        || old.direction_rtl != new.direction_rtl
        || old.underline != new.underline
        || old.line_through != new.line_through
        || old.text_transform != new.text_transform
        || old.white_space != new.white_space
        || old.list_style_type != new.list_style_type
        || old.border_collapse != new.border_collapse
        || old.border_spacing != new.border_spacing
        || old.border_spacing_y != new.border_spacing_y
        || old.caption_bottom != new.caption_bottom
        || old.cursor_pointer != new.cursor_pointer
        || old.cursor != new.cursor
        || old.outline_none != new.outline_none
        || old.outline_visible != new.outline_visible
        || old.outline_width != new.outline_width
        || old.outline_color != new.outline_color
        || old.outline_offset != new.outline_offset
        || old.pointer_events_none != new.pointer_events_none
        || old.pointer_events != new.pointer_events
        || old.dark_color_scheme != new.dark_color_scheme
        || old.text_shadow != new.text_shadow
        || old.box_shadows != new.box_shadows
        || old.before_content != new.before_content
        || old.after_content != new.after_content
        || match (&old.before_block, &new.before_block) {
            (Some(a), Some(b)) => hover_style_differs(a, b),
            (None, None) => false,
            _ => true,
        }
        || match (&old.after_block, &new.after_block) {
            (Some(a), Some(b)) => hover_style_differs(a, b),
            (None, None) => false,
            _ => true,
        }
        || old.after_positioned.is_some() != new.after_positioned.is_some()
        || old.mask_image_url != new.mask_image_url
        || match (&old.mask_gradients, &new.mask_gradients) {
            (Some(a), Some(b)) => !std::rc::Rc::ptr_eq(a, b),
            (None, None) => false,
            _ => true,
        }
        || old.content_url != new.content_url
        || old.appearance_none != new.appearance_none
        || old.accent_color != new.accent_color
        || old.width_intrinsic != new.width_intrinsic
        || old.min_width_intrinsic != new.min_width_intrinsic
        || old.max_width_intrinsic != new.max_width_intrinsic
        || old.height_intrinsic != new.height_intrinsic
        || old.clip_rect != new.clip_rect
        || old.clip_inset != new.clip_inset
        || old.clip_path != new.clip_path
        || old.object_fit != new.object_fit
        || old.object_position != new.object_position
}

// Compare exact feature values instead of using a lossy hash to authorize reuse.
#[derive(PartialEq, Eq, Clone, Copy)]
struct State {
    namespace: Namespace,
    parent: Option<NodeId>,
    flags: [bool; 14],
}

struct Entry {
    state: State,
    tag: String,
    attrs: Vec<(String, String)>,
    children: Vec<NodeId>,
    own_changed: bool,
    subtree_changed: bool,
    later_changed: bool,
    relations: u128,
    order_changed: bool,
    never_reuse: bool,
    invalid: bool,
    seen: bool,
    style: Option<ComputedStyle>,
}

impl Entry {
    fn new(el: &ElementData, state: State) -> Self {
        Self {
            state,
            tag: el.tag_name.clone(),
            attrs: el.attributes.clone(),
            children: Vec::new(),
            own_changed: true,
            subtree_changed: true,
            later_changed: false,
            relations: 0,
            order_changed: true,
            never_reuse: false,
            invalid: true,
            seen: false,
            style: None,
        }
    }
}
#[derive(Default)]
pub(super) struct Elements {
    entries: HashMap<NodeId, Entry>,
}

impl Elements {
    pub(super) fn get(&self, id: NodeId) -> Option<&ComputedStyle> {
        let e = self.entries.get(&id)?;
        if e.invalid { None } else { e.style.as_ref() }
    }
    pub(super) fn store(&mut self, id: NodeId, style: &ComputedStyle) {
        if let Some(e) = self.entries.get_mut(&id)
            && !e.never_reuse
        {
            e.style = Some(style.clone());
            e.invalid = false;
        }
    }
    fn prepare(
        &mut self,
        doc: &Document,
        interaction: &InteractionState,
        relational: &[Relation],
    ) -> bool {
        let Some(root) = doc.document_element() else {
            return false;
        };
        let within: HashSet<_> = interaction
            .focused
            .into_iter()
            .flat_map(|id| doc.ancestors(id))
            .collect();
        let active_chain: HashSet<_> = interaction
            .active
            .into_iter()
            .flat_map(|id| std::iter::once(id).chain(doc.event_path(id, true)))
            .collect();
        let mut count = 0;
        let mut bytes = 0usize;
        let mut visit = vec![root];
        let mut order = Vec::new();
        while let Some(node) = visit.pop() {
            let Some(el) = doc.as_element(node) else {
                continue;
            };
            count += 1;
            bytes = bytes.saturating_add(el.tag_name.len());
            for (name, value) in &el.attributes {
                bytes = bytes.saturating_add(
                    name.len() + value.len() + std::mem::size_of::<(String, String)>(),
                );
            }
            if count > 32768 || bytes > 16 * 1024 * 1024 {
                return false;
            }
            let mut children = doc.children(node);
            let empty = children.iter().all(|id| match &doc.nodes[id.0].kind {
                NodeKind::Comment(_) => true,
                NodeKind::Text(t) => t.is_empty(),
                _ => false,
            });
            children.retain(|&id| doc.as_element(id).is_some());
            let has_shadow = doc.shadow_root(node).is_some();
            let parent_id = doc.nodes[node.0].parent;
            let parent_has_shadow = parent_id.is_some_and(|p| doc.shadow_root(p).is_some());
            let shadow_affected = has_shadow
                || parent_has_shadow
                || doc.shadow_scope(node).is_some()
                || doc.assigned_slot(node).is_some();
            let state = State {
                namespace: el.namespace,
                parent: parent_id,
                flags: [
                    el.input_value.is_empty(),
                    el.checked,
                    el.selected,
                    el.disabled,
                    empty,
                    doc.fullscreen.contains(&node),
                    interaction.focused == Some(node),
                    active_chain.contains(&node),
                    interaction.hovered.contains(&node),
                    within.contains(&node),
                    el.tag_name == "a"
                        && el
                            .get_attr("href")
                            .is_some_and(|h| interaction.visited_hrefs.contains(h)),
                    has_shadow,
                    doc.is_modal_dialog(node),
                    doc.is_defined_element(node),
                ],
            };
            let e = self
                .entries
                .entry(node)
                .or_insert_with(|| Entry::new(el, state));
            let changed = e.state != state || e.tag != el.tag_name || e.attrs != el.attributes;
            if changed {
                e.state = state;
                e.tag.clone_from(&el.tag_name);
                e.attrs.clone_from(&el.attributes);
            }
            e.seen = true;
            e.own_changed = changed || (!shadow_affected && e.style.is_none());
            e.order_changed = e.children != children;
            e.subtree_changed = e.own_changed || e.order_changed;
            e.later_changed = false;
            e.never_reuse = shadow_affected;
            e.invalid = false;
            e.children = children;
            order.push(node);
            visit.extend(e.children.iter().rev().copied());
        }
        self.entries.retain(|_, e| std::mem::take(&mut e.seen));
        if !relational.is_empty() {
            let check_siblings = relational.iter().any(Relation::crosses_siblings);
            for &id in order.iter().rev() {
                if !self.entries[&id].subtree_changed {
                    continue;
                }
                if check_siblings {
                    let mut later = self.entries[&id].order_changed;
                    for i in (0..self.entries[&id].children.len()).rev() {
                        let child = self.entries[&id].children[i];
                        let entry = self.entries.get_mut(&child).unwrap();
                        entry.later_changed = later;
                        later |= entry.subtree_changed;
                    }
                }
                if let Some(p) = doc.nodes[id.0]
                    .parent
                    .and_then(|p| self.entries.get_mut(&p))
                {
                    p.subtree_changed = true;
                }
            }
        }

        // Top-down propagation handles inheritance, ancestor selectors and
        // subsequent siblings. Evaluate :has() again only at possible anchors
        // affected by a descendant or (for + / ~) a following sibling.
        let update = |item: &mut Entry, id: NodeId, inherited: bool| {
            let mut propagated = inherited || item.own_changed;
            if !relational.is_empty() && (propagated || item.subtree_changed || item.later_changed) {
                let next = Relation::evaluate(relational, doc, id, interaction);
                propagated |= item.relations != next;
                item.relations = next;
            }
            // Shadow hosts and slotted children always recompute fresh without
            // unnecessarily invalidating following light-DOM siblings.
            item.invalid = propagated || item.never_reuse;
            propagated
        };
        update(self.entries.get_mut(&root).unwrap(), root, false);
        for id in order {
            let e = &self.entries[&id];
            let mut invalid = e.invalid || e.order_changed;
            let n = e.children.len();
            for i in 0..n {
                let child = self.entries[&id].children[i];
                let Some(k) = self.entries.get_mut(&child) else {
                    return false;
                };
                invalid = update(k, child, invalid);
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parse_stylesheet, style::compute_styles_from_root};
    use ferrum_html::parse_html;

    fn check(
        cache: &mut StyleCache,
        doc: &Document,
        sheets: &[Rc<Stylesheet>],
        interaction: &InteractionState,
        vp: MediaViewport,
    ) {
        let cached = cache.compute(doc, sheets, vp, interaction);
        let expected = compute_styles_from_root(
            doc,
            doc.root(),
            sheets.iter().map(Rc::as_ref),
            vp,
            interaction,
        );
        assert_eq!(cached.len(), expected.len());
        for (id, style) in &cached {
            let pair = |st: &ComputedStyle| {
                format!(
                    "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
                    st.display,
                    st.color,
                    st.background_color,
                    st.width,
                    st.font_size,
                    st.before_content,
                    st.height,
                    st.font_weight
                )
            };
            assert_eq!(pair(style), pair(&expected[id]), "stale node {id:?}");
        }
    }
    #[test]
    fn cache_invalidates_selectors_in_both_directions_and_preserves_siblings() {
        let mut doc = parse_html(
            "<body><article><header></header><section><i id=m></i></section><aside></aside><output></output></article><p></p>",
        );
        let sheet = Rc::new(parse_stylesheet(
            r#"
        article:has(.active) aside {width:101px}
        section:has([checked]) ~ output {width:10rem}
        :where(article:has(:focus)) header {font-size:22px}
        i:empty{font-size:20px}
        section.hot + aside{height:37px}
        section.hot ~ output{color:green}
        header:nth-last-child(4){background:#bdf}
        section + aside:hover{font-weight:700}
        p:hover{height:14px}
        i::before{content:attr(id)}
        [DATA-K]{width:35px}
        @media(max-width:500px){i{height:14px}}
        "#,
        ));
        let mut sheets = vec![sheet];
        let mut cache = StyleCache::default();
        let mut interaction = InteractionState::default();
        let mut view = MediaViewport::default();
        let m = doc.get_element_by_id("m").unwrap();
        let section = doc.nodes[m.0].parent.unwrap();
        let article = doc.nodes[section.0].parent.unwrap();
        let aside = doc.element_children(article)[2];
        macro_rules! verify {
            () => {
                check(&mut cache, &doc, &sheets, &interaction, view)
            };
        }
        verify!();
        verify!();
        assert!(!cache.nodes.entries[&aside].invalid);
        doc.set_attribute(m, "class", "active");
        verify!();
        doc.set_attribute(m, "checked", "");
        verify!();
        doc.set_attribute(m, "DATA-K", "a");
        verify!();
        doc.set_attribute(section, "class", "hot");
        verify!();
        doc.set_text_content(m, "yes");
        verify!();
        doc.remove_attribute(m, "class");
        verify!();
        doc.remove_attribute(section, "class");
        verify!();
        doc.set_attribute(m, "id", "updated");
        verify!();
        interaction.hovered.insert(aside);
        verify!();
        interaction.focused = Some(m);
        verify!();
        interaction.focused = None;
        verify!();
        let late = doc.create_element("label", Namespace::Html, vec![]);
        doc.append_child(article, late);
        verify!();
        doc.insert_before(article, late, Some(section));
        verify!();
        doc.detach(late);
        verify!();
        doc.detach(section);
        verify!();
        doc.insert_before(article, section, Some(aside));
        verify!();
        view.width = 490.;
        verify!();
        sheets.push(Rc::new(parse_stylesheet(
            "section {color:red} aside{height:67px}",
        )));
        verify!();
        sheets.swap(0, 1);
        verify!();
        sheets.remove(0);
        verify!();
    }

    #[test]
    fn filter_allows_sibling_ancestors_and_case_insensitive_attribute_names() {
        let mut doc = parse_html(
            "<body><div class=before></div><article><header></header><section><i id=m></i></section></article>",
        );
        let m = doc.get_element_by_id("m").unwrap();
        doc.set_attribute(m, "DATA-K", "1");
        let sheet = parse_stylesheet(
            ".before+article header~section > i[DATA-k]{height:81px}[data-k]{width:12px}",
        );
        let styles = crate::compute_styles(
            &doc,
            &[sheet],
            MediaViewport::default(),
            &InteractionState::default(),
        );
        assert_eq!(styles[&m].height.resolve(0.), Some(81.));
        assert_eq!(styles[&m].width.resolve(0.), Some(12.));
    }

    #[test]
    fn relative_anchors_update_across_siblings_and_reuse_unrelated_styles() {
        let mut doc = parse_html(
            "<main id=root><p id=f></p>text <div id=d><em id=e></em></div><b id=b></b><article></article></main>",
        );
        let root = doc.get_element_by_id("root").unwrap();
        let f = doc.get_element_by_id("f").unwrap();
        let d = doc.get_element_by_id("d").unwrap();
        let e = doc.get_element_by_id("e").unwrap();
        let b = doc.get_element_by_id("b").unwrap();
        let sheets = [Rc::new(parse_stylesheet(
            r#"
            main:not(:has(> div .on)) {color:green}
            p:has(+ div > em.on) {height:75px}
            p:has(~ b.alert) {width:81px}
            p:has(+ div > em.on) ~ article {width:90px}
            div:has(> em:focus, + .alert) {height:27px}
            :has(> .warn) {font-weight:700}
            div:has(main em){width:999px}
        "#,
        ))];
        let mut cache = StyleCache::default();
        let mut state = InteractionState::default();
        let vp = MediaViewport::default();
        macro_rules! refresh {
            () => {
                check(&mut cache, &doc, &sheets, &state, vp)
            };
        }
        refresh!();
        let before = cache.nodes.get(root).unwrap().clone();
        doc.set_attribute(e, "title", "update");
        refresh!();
        assert!(Rc::ptr_eq(&before.0, &cache.nodes.get(root).unwrap().0));
        state.focused = Some(e);
        refresh!();
        assert_eq!(cache.nodes.get(d).unwrap().height.resolve(0.), Some(27.));
        assert_ne!(cache.nodes.get(d).unwrap().width.resolve(0.), Some(999.));
        state.focused = None;
        doc.set_attribute(e, "class", "on");
        refresh!();
        assert_eq!(cache.nodes.get(f).unwrap().height.resolve(0.), Some(75.));
        doc.set_attribute(b, "class", "alert");
        refresh!();
        assert_eq!(cache.nodes.get(f).unwrap().width.resolve(0.), Some(81.));
        doc.detach(d);
        refresh!();
        assert_ne!(cache.nodes.get(f).unwrap().height.resolve(0.), Some(75.));
        doc.insert_before(root, d, Some(b));
        refresh!();
        doc.set_attribute(e, "class", "warn");
        refresh!();
        doc.detach(b);
        refresh!();
        doc.remove_attribute(e, "class");
        refresh!();
    }

    #[test]
    fn shadow_trees_preserve_correctness_while_reusing_light_dom_siblings() {
        let mut doc = parse_html(
            "<body><div id='host'><span id='slotted'>hi</span></div><section id='sib'><p id='leaf'>ok</p></section></body>",
        );
        let host = doc.get_element_by_id("host").unwrap();
        let sib = doc.get_element_by_id("sib").unwrap();
        let leaf = doc.get_element_by_id("leaf").unwrap();
        let shadow = doc
            .attach_shadow(ferrum_html::ShadowRoot {
                host,
                closed: false,
                declarative: false,
                delegates_focus: false,
                manual: false,
                clonable: false,
                serializable: false,
            })
            .unwrap();
        let slot = doc.create_element("slot", Namespace::Html, vec![]);
        doc.append_child(shadow, slot);

        let doc_sheet = Rc::new(parse_stylesheet(
            "#sib { width: 200px; } #leaf { color: green; }",
        ));
        let mut shadow_sheet = parse_stylesheet(
            ":host { height: 60px; } ::slotted(span) { font-weight: 700; }",
        );
        shadow_sheet.scope = Some(shadow);
        let sheets = [doc_sheet, Rc::new(shadow_sheet)];
        let mut cache = StyleCache::default();
        let state = InteractionState::default();
        let vp = MediaViewport::default();

        check(&mut cache, &doc, &sheets, &state, vp);
        let sib_before = cache.nodes.get(sib).unwrap().clone();
        let leaf_before = cache.nodes.get(leaf).unwrap().clone();
        check(&mut cache, &doc, &sheets, &state, vp);
        assert!(Rc::ptr_eq(&sib_before.0, &cache.nodes.get(sib).unwrap().0));
        assert!(Rc::ptr_eq(&leaf_before.0, &cache.nodes.get(leaf).unwrap().0));
        assert!(cache.nodes.get(host).is_none());
    }

    #[test]
    fn localized_hover_propagates_direction_to_unhovered_descendants() {
        let doc = parse_html("<body><div id='p'><div><span id='leaf'>text</span></div></div></body>");
        let sheets = [Rc::new(parse_stylesheet(
            "#p:hover { direction: rtl } #leaf { padding-inline-start: 11px }",
        ))];
        let p = doc.get_element_by_id("p").unwrap();
        let leaf = doc.get_element_by_id("leaf").unwrap();
        let vp = MediaViewport::default();
        let mut cache = StyleCache::default();
        let mut interaction = InteractionState::default();
        let mut styles = cache.compute(&doc, &sheets, vp, &interaction);
        for hover in [true, false] {
            interaction.hovered.clear();
            if hover {
                interaction.hovered.insert(p);
            }
            let delta = cache.compute_hover_delta(&doc, &sheets, vp, &interaction, &[p], &styles)
                .expect("localized direction change");
            styles.extend(delta);
            let full = compute_styles_from_root(
                &doc, doc.root(), sheets.iter().map(Rc::as_ref), vp, &interaction,
            );
            let cached = cache.compute(&doc, &sheets, vp, &interaction);
            for cascade in [&styles, &cached] {
                assert_eq!(cascade[&leaf].direction_rtl, hover);
                assert_eq!(cascade[&leaf].padding_left, full[&leaf].padding_left);
                assert_eq!(cascade[&leaf].padding_right, full[&leaf].padding_right);
            }
        }
    }

    #[test]
    fn localized_hover_delta_updates_only_affected_nodes_and_matches_full_cascade() {
        let mut html = String::from("<body><main id='m'>");
        for i in 0..80 {
            html.push_str(&format!(
                "<p id='p{i}'><a id='a{i}' href='#{i}'>Link {i}</a></p>"
            ));
        }
        html.push_str(
            "<div id='card' class='card'><span id='title' class='title'>T</span></div>\
             <button id='btn' class='btn'>B</button><div id='tip' class='tip'>Tip</div>\
             <div id='varbox' class='varbox'><em id='varleaf'>V</em></div></main></body>",
        );
        let doc = parse_html(&html);
        let sheets = [Rc::new(parse_stylesheet(
            r#"
            a { text-decoration: none; }
            a:hover { color: rgb(220, 38, 38); text-decoration: underline; }
            .card:hover .title { color: rgb(16, 185, 129); }
            .btn:hover + .tip { color: rgb(37, 99, 235); }
            .varbox:hover { --ink: rgb(234, 88, 12); }
            .varbox em { color: var(--ink, rgb(10, 10, 10)); }
            "#,
        ))];
        let vp = MediaViewport::default();
        let mut cache = StyleCache::default();
        let mut interaction = InteractionState::default();
        let mut styles = cache.compute(&doc, &sheets, vp, &interaction);

        let verify_hover = |cache: &mut StyleCache,
                            styles: &mut HashMap<NodeId, ComputedStyle>,
                            interaction: &InteractionState,
                            changed: &[NodeId],
                            max_recomputed: usize| {
            let delta = cache
                .compute_hover_delta(&doc, &sheets, vp, interaction, changed, styles)
                .expect("expected localized hover delta");
            assert!(
                delta.len() <= max_recomputed,
                "expected <= {max_recomputed} recomputed nodes, got {}",
                delta.len()
            );
            styles.extend(delta);
            let expected = compute_styles_from_root(
                &doc,
                doc.root(),
                sheets.iter().map(Rc::as_ref),
                vp,
                interaction,
            );
            assert_eq!(styles.len(), expected.len());
            for (id, st) in styles.iter() {
                let exp = &expected[id];
                assert_eq!(st.color, exp.color, "color mismatch on {id:?}");
                assert_eq!(st.underline, exp.underline, "underline mismatch on {id:?}");
            }
        };

        // 1. Hovering link a5 in an 80-paragraph article recomputes ONLY p5/a5 (not p6..p79!).
        let p5 = doc.get_element_by_id("p5").unwrap();
        let a5 = doc.get_element_by_id("a5").unwrap();
        interaction.hovered.insert(p5);
        interaction.hovered.insert(a5);
        verify_hover(&mut cache, &mut styles, &interaction, &[p5, a5], 4);
        assert_eq!(styles[&a5].color, crate::CssColor::rgb(220, 38, 38));
        assert!(styles[&a5].underline);

        // 2. Moving hover to .card updates descendant .title.
        let card = doc.get_element_by_id("card").unwrap();
        let title = doc.get_element_by_id("title").unwrap();
        interaction.hovered.clear();
        interaction.hovered.insert(card);
        verify_hover(&mut cache, &mut styles, &interaction, &[p5, a5, card], 8);
        assert_eq!(styles[&title].color, crate::CssColor::rgb(16, 185, 129));
        assert!(!styles[&a5].underline);

        // 3. Hovering .btn updates immediate next sibling .tip via `.btn:hover + .tip`.
        let btn = doc.get_element_by_id("btn").unwrap();
        let tip = doc.get_element_by_id("tip").unwrap();
        interaction.hovered.clear();
        interaction.hovered.insert(btn);
        verify_hover(&mut cache, &mut styles, &interaction, &[card, btn], 8);
        assert_eq!(styles[&tip].color, crate::CssColor::rgb(37, 99, 235));

        // 4. Hovering .varbox propagates custom property `--ink` into descendant `em`.
        let varbox = doc.get_element_by_id("varbox").unwrap();
        let varleaf = doc.get_element_by_id("varleaf").unwrap();
        interaction.hovered.clear();
        interaction.hovered.insert(varbox);
        verify_hover(&mut cache, &mut styles, &interaction, &[btn, varbox], 8);
        assert_eq!(styles[&varleaf].color, crate::CssColor::rgb(234, 88, 12));

        // 5. Subsequent full cache.compute() remains 100% consistent with cached hover flags.
        check(&mut cache, &doc, &sheets, &interaction, vp);
    }
}
