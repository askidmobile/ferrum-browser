//! CSS Layout Engine: Block, Inline (TrueType word-wrapping), Flexbox, CSS Grid,
//! HTML Table (`colspan` & auto-column sizing), Floats, and `relative`/`absolute`/`fixed` positioning.

use crate::box_model::*;
use ferrum_css::*;
use ferrum_html::{Document, NodeId, NodeKind};
use ferrum_image::ImageResource;
use ferrum_render::FontSystem;
use std::collections::{HashMap, HashSet};

mod incremental;
pub use incremental::TextLayoutCache;



pub struct LayoutContext<'a> {
    pub doc: &'a Document,
    pub styles: &'a HashMap<NodeId, ComputedStyle>,
    pub fonts: &'a mut FontSystem,
    pub images: &'a HashMap<String, ImageResource>,
    pub viewport_w: f32,
    pub viewport_h: f32,
}

#[derive(Clone)]
pub(super) struct InheritedTypoPseudo {
    pseudo: ComputedStyle,
    base: ComputedStyle,
    blocked: u16,
}

#[derive(Clone, Default)]
pub(super) struct TypoPropagation {
    first_line: Vec<InheritedTypoPseudo>,
    first_letter: Vec<InheritedTypoPseudo>,
}

impl TypoPropagation {
    fn is_empty(&self) -> bool {
        self.first_line.is_empty() && self.first_letter.is_empty()
    }
}

/// Returns `true` for Unicode punctuation categories `Ps` (Open), `Pe` (Close),
/// `Pi` (Initial quote), `Pf` (Final quote), and `Po` (Other) included in
/// `::first-letter` per CSS Pseudo-Elements Level 4 §2.2.1.
fn is_first_letter_punct(ch: char) -> bool {
    matches!(
        ch,
        // ASCII Ps / Pe / Po (excludes Pd '-' and Pc '_')
        '!' | '"' | '#' | '%' | '&' | '\'' | '(' | ')' | '*' | ',' | '.' | '/'
            | ':' | ';' | '?' | '@' | '[' | '\\' | ']' | '{' | '}'
            // Latin-1 Ps / Pe / Pi / Pf / Po
            | '\u{00A1}' | '\u{00A7}' | '\u{00AB}' | '\u{00B6}' | '\u{00B7}'
            | '\u{00BB}' | '\u{00BF}'
            // General Punctuation: quotes (Pi/Pf/Ps/Pe) & Po (excludes Pd dashes)
            | '\u{2016}'..='\u{2027}'
            | '\u{2030}'..='\u{203E}'
            | '\u{2041}'..='\u{2043}'
            | '\u{2045}'..='\u{2051}'
            | '\u{2053}'
            | '\u{2055}'..='\u{205E}'
            // Brackets & supplemental punctuation
            | '\u{207D}' | '\u{207E}' | '\u{208D}' | '\u{208E}'
            | '\u{2308}'..='\u{230B}'
            | '\u{2329}' | '\u{232A}'
            | '\u{2768}'..='\u{2775}'
            | '\u{27C5}' | '\u{27C6}'
            | '\u{27E6}'..='\u{27EF}'
            | '\u{2983}'..='\u{2998}'
            | '\u{29D8}'..='\u{29DB}'
            | '\u{29FC}' | '\u{29FD}'
            | '\u{2E00}'..='\u{2E16}'
            | '\u{2E18}'..='\u{2E19}'
            | '\u{2E1B}' | '\u{2E1E}'..='\u{2E29}'
            | '\u{2E2A}'..='\u{2E39}'
            | '\u{2E3C}'..='\u{2E3F}'
            | '\u{2E41}'..='\u{2E49}'
            // CJK Symbols & Punctuation (Ps/Pe/Po)
            | '\u{3001}'..='\u{3003}'
            | '\u{3008}'..='\u{3011}'
            | '\u{3014}'..='\u{301B}'
            | '\u{301D}'..='\u{301F}'
            | '\u{30FB}'
            // Fullwidth & Halfwidth Ps / Pe / Po
            | '\u{FE10}'..='\u{FE19}'
            | '\u{FE35}'..='\u{FE44}'
            | '\u{FE47}' | '\u{FE48}'
            | '\u{FE50}'..='\u{FE52}'
            | '\u{FE54}'..='\u{FE57}'
            | '\u{FE59}'..='\u{FE61}'
            | '\u{FE68}' | '\u{FE6A}' | '\u{FE6B}'
            | '\u{FF01}'..='\u{FF03}'
            | '\u{FF05}'..='\u{FF0A}'
            | '\u{FF0C}' | '\u{FF0E}' | '\u{FF0F}'
            | '\u{FF1A}' | '\u{FF1B}' | '\u{FF1F}' | '\u{FF20}'
            | '\u{FF3B}'..='\u{FF3D}'
            | '\u{FF5B}' | '\u{FF5D}'
            | '\u{FF5F}'..='\u{FF65}'
    )
}

/// Computes the byte end offset of the `::first-letter` selection within `s`
/// per CSS Pseudo-Elements Level 4 §2.2.1: any leading `Ps/Pe/Pi/Pf/Po`
/// punctuation, followed by one typographic letter unit (grapheme cluster),
/// followed by any adjacent trailing `Ps/Pe/Pi/Pf/Po` punctuation.
/// Returns `None` if `s` contains no non-punctuation grapheme cluster.
fn first_letter_end_offset(s: &str) -> Option<usize> {
    if s.is_empty() {
        return None;
    }
    let mut bounds: Vec<usize> = ferrum_render::text::grapheme_boundaries(s).collect();
    if bounds.last().copied() != Some(s.len()) {
        bounds.push(s.len());
    }
    if bounds.len() < 2 {
        return None;
    }
    let is_punct_cluster = |start: usize, end: usize| {
        s[start..end].chars().next().is_some_and(is_first_letter_punct)
    };
    let mut idx = 0usize;
    let count = bounds.len() - 1;
    while idx < count && is_punct_cluster(bounds[idx], bounds[idx + 1]) {
        idx += 1;
    }
    if idx >= count {
        return None;
    }
    idx += 1;
    while idx < count && is_punct_cluster(bounds[idx], bounds[idx + 1]) {
        idx += 1;
    }
    Some(bounds[idx])
}

struct LayoutSession<'a, 'b> {
    text_cache: Option<&'a mut TextLayoutCache>,
    ctx: &'a mut LayoutContext<'b>,
    intrinsic_cache: HashMap<NodeId, f32>,
    inline_spaces: HashMap<NodeId, (f32,f32)>,
    inline_insets: bool,
    /// Counts flattened relative inline ancestors seen by the atom collector.
    /// `layout_inline_flow_items_ex` compares it around a batch to flag the
    /// owning block for reuse refusal (`LayoutNode::has_inline_relative`).
    inline_relative_seen: u64,
    min_cache: HashMap<NodeId, f32>,
    static_positions: HashMap<NodeId, StaticPosition>,
    inline_containers: HashMap<NodeId, Rect>,
    inline_pieces: HashMap<NodeId, Vec<Rect>>,
    /// Floats from enclosing non-BFC blocks (page coordinates) that shorten
    /// line boxes inside the block currently being laid out.
    outer_floats: Vec<(FloatMode, Rect)>,
    // Bound the total generated fragments across nested multi-column spans.
    fragment_count: usize,
    positioned: HashMap<NodeId, Vec<(NodeId, StaticPosition)>>,
    depth: usize,
    flex_pass: u8,
    viewport_overflow: NodeId,
    /// Typographic pseudo-elements (`::first-line` / `::first-letter`) propagated
    /// from enclosing block containers down the first in-flow block path.
    pending_typo: Option<TypoPropagation>,
    /// Set when the current block subtree formats a first line or hits a
    /// non-block-container in-flow child, preventing subsequent siblings from
    /// inheriting ancestor `::first-line` / `::first-letter`.
    consumed_first_line: bool,
    /// True if any text run in the built tree received `::first-line` or
    /// `::first-letter` styling (enables O(1) fast-path skip in paint-only updates).
    has_typographic_pseudo_runs: bool,
    /// Precomputed DOM-order `list-item` counter ordinals for element boxes
    /// (ensuring block, inline-level, floated, flex, grid, and positioned list
    /// items share consistent numbering regardless of layout pass order).
    list_ordinals: HashMap<NodeId, usize>,
    /// Precomputed DOM-order `list-item` counter ordinals for `::before`/`::after`
    /// pseudo-elements (`(owner_id, is_before)`).
    pseudo_list_ordinals: HashMap<(NodeId, bool), usize>,
    /// Incremental pass: previous-pass boxes are reused for unchanged block
    /// children instead of being rebuilt from scratch.
    update_pass: bool,
    /// DOM nodes whose boxes were dropped this pass (removed children and
    /// unmatched previous boxes). Callers prune side tables with it.
    prune_ids: Vec<NodeId>,
    /// Nodes whose computed style changed since the previous pass, lifted to
    /// their ancestors: wholesale subtree reuse refuses these roots because
    /// DOM stamps cannot see cascade-only changes.
    style_dirty_roots: HashSet<NodeId>,
    /// True when no previous style map was supplied: nothing is provably
    /// unchanged, so every wholesale subtree reuse is refused.
    style_dirty_all: bool,
    /// Root of the current layout pass; root-box margins do not collapse
    /// with its in-flow children (CSS 2.1 §8.3.1).
    root_dom: NodeId,
    /// Epoch stamped on boxes laid out from scratch in this pass.
    layout_epoch: u64,
}

impl LayoutSession<'_, '_> {
    fn list_ordinal(&self, id: NodeId) -> usize {
        self.list_ordinals.get(&id).copied().unwrap_or(1)
    }

    fn pseudo_list_ordinal(&self, owner: NodeId, before: bool) -> usize {
        self.pseudo_list_ordinals
            .get(&(owner, before))
            .copied()
            .unwrap_or(1)
    }
}

fn collect_list_item_ordinals(
    doc: &Document,
    styles: &HashMap<NodeId, ComputedStyle>,
    root: NodeId,
) -> (HashMap<NodeId, usize>, HashMap<(NodeId, bool), usize>) {
    let any_list_item = styles.values().any(|s| {
        s.display.is_list_item()
            || s.before_block
                .as_deref()
                .is_some_and(|b| b.display.is_list_item())
            || s.after_block
                .as_deref()
                .is_some_and(|a| a.display.is_list_item())
    });
    if !any_list_item {
        return (HashMap::new(), HashMap::new());
    }

    fn is_list_scope_element(doc: &Document, id: NodeId) -> bool {
        doc.as_element(id)
            .is_some_and(|el| matches!(el.tag_name.as_str(), "ol" | "ul" | "menu" | "dir"))
    }

    #[allow(clippy::too_many_arguments)]
    fn walk(
        doc: &Document,
        styles: &HashMap<NodeId, ComputedStyle>,
        parent: NodeId,
        counter: &mut usize,
        has_explicit_scope: bool,
        depth: usize,
        out_elems: &mut HashMap<NodeId, usize>,
        out_pseudos: &mut HashMap<(NodeId, bool), usize>,
    ) {
        if depth >= 256 || ferrum_platform::stack_is_low() {
            return;
        }
        if let Some(pst) = styles.get(&parent)
            && pst.before_content.is_some()
            && pst
                .before_block
                .as_deref()
                .is_some_and(|b| b.display != Display::None && b.display.is_list_item())
        {
            *counter += 1;
            out_pseudos.insert((parent, true), *counter);
        }
        for child in doc.flat_elements(parent) {
            let Some(st) = styles.get(&child) else {
                continue;
            };
            let disp = used_display(doc, child, st);
            if disp == Display::None
                || (disp == Display::Contents && contents_acts_as_none(doc, child))
            {
                continue;
            }
            if disp == Display::Contents {
                if is_list_scope_element(doc, child) {
                    let mut child_counter = 0usize;
                    walk(
                        doc,
                        styles,
                        child,
                        &mut child_counter,
                        true,
                        depth + 1,
                        out_elems,
                        out_pseudos,
                    );
                } else {
                    walk(
                        doc,
                        styles,
                        child,
                        counter,
                        has_explicit_scope,
                        depth + 1,
                        out_elems,
                        out_pseudos,
                    );
                }
                continue;
            }
            if disp.is_list_item() {
                *counter += 1;
                out_elems.insert(child, *counter);
            }
            if is_list_scope_element(doc, child) {
                let mut child_counter = 0usize;
                walk(
                    doc,
                    styles,
                    child,
                    &mut child_counter,
                    true,
                    depth + 1,
                    out_elems,
                    out_pseudos,
                );
            } else if has_explicit_scope
                || (!disp.is_list_item()
                    && matches!(
                        disp,
                        Display::Inline | Display::Ruby | Display::RubyBase | Display::RubyText
                    ))
            {
                walk(
                    doc,
                    styles,
                    child,
                    counter,
                    has_explicit_scope,
                    depth + 1,
                    out_elems,
                    out_pseudos,
                );
            } else {
                let mut child_counter = 0usize;
                walk(
                    doc,
                    styles,
                    child,
                    &mut child_counter,
                    false,
                    depth + 1,
                    out_elems,
                    out_pseudos,
                );
            }
        }
        if let Some(pst) = styles.get(&parent)
            && pst.after_content.is_some()
            && pst
                .after_block
                .as_deref()
                .is_some_and(|a| a.display != Display::None && a.display.is_list_item())
        {
            *counter += 1;
            out_pseudos.insert((parent, false), *counter);
        }
    }

    let mut out_elems = HashMap::new();
    let mut out_pseudos = HashMap::new();
    if let Some(st) = styles.get(&root) {
        let disp = used_display(doc, root, st);
        if disp != Display::None {
            if disp.is_list_item() {
                out_elems.insert(root, 1);
            }
            let mut counter = 0usize;
            let explicit = is_list_scope_element(doc, root);
            walk(
                doc,
                styles,
                root,
                &mut counter,
                explicit,
                0,
                &mut out_elems,
                &mut out_pseudos,
            );
        }
    }
    (out_elems, out_pseudos)
}

/// Relative to the formatting parent's content box. The parent can still
/// move during flex/grid alignment before we resolve the final insets.
#[derive(Clone, Copy, Default)]
struct StaticPosition {
    x: f32,
    y: f32,
}

impl<'a, 'b> std::ops::Deref for LayoutSession<'a, 'b> {
    type Target = LayoutContext<'b>;
    fn deref(&self) -> &Self::Target {
        self.ctx
    }
}

impl<'a, 'b> std::ops::DerefMut for LayoutSession<'a, 'b> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.ctx
    }
}

pub fn viewport_overflow_element(doc:&Document,styles:&HashMap<NodeId,ComputedStyle>)->Option<NodeId>{
    let html=doc.document_element()?;
    if styles.get(&html).is_some_and(|s|!s.overflow_hidden)
        && doc.as_element(html).is_some_and(|el|el.tag_name=="html")
        && let Some(body)=doc.body() && doc.nodes[body.0].parent==Some(html)
        && styles.get(&body).is_some_and(|s|!matches!(s.display, Display::None|Display::Contents)){
        Some(body)
    }else{Some(html)}
}
pub fn build_layout_tree(ctx: LayoutContext<'_>) -> LayoutTree {
    build_with_cache(ctx, None, None, HashSet::new(), true, true)
}

/// Root DOM node a layout pass lays out: the fullscreen top layer, the
/// document element, or the document root for fragment-only documents.
pub fn layout_root_dom(doc: &Document) -> NodeId {
    doc.fullscreen
        .last()
        .copied()
        .or_else(|| doc.document_element())
        .unwrap_or_else(|| doc.root())
}

/// Inputs that must be identical between two passes for the second one to
/// update the first tree incrementally. Compare with the tree's stored
/// [`LayoutTree::fingerprint`].
pub fn compute_fingerprint(
    ctx: &LayoutContext<'_>,
    sheets: &[std::rc::Rc<ferrum_css::Stylesheet>],
    images_revision: u64,
    interaction: &ferrum_css::InteractionState,
    dark_mode: bool,
    reduced_motion: bool,
) -> LayoutFingerprint {
    LayoutFingerprint {
        viewport_w_bits: ctx.viewport_w.to_bits() as u64,
        viewport_h_bits: ctx.viewport_h.to_bits() as u64,
        doc_epoch: ctx.doc.epoch.get(),
        fonts_epoch: ctx.fonts.metrics_epoch(),
        images_revision,
        media_generation: ctx.doc.media_generation,
        sheets: sheets.iter().map(|s| std::rc::Rc::as_ptr(s) as usize).collect(),
        interaction: interaction.clone(),
        dark_mode,
        reduced_motion,
        animations_active: false,
        style_feedback: false,
        style_checks_cached: false,
        has_ch_dimensions: false,
        has_inline_relative_ruby: false,
        has_float: false,
    }
}

/// Re-lays the previous tree in place: unchanged block subtrees reuse their
/// boxes (translated to their new slots), mutated subtrees re-layout, and
/// everything else falls back to the same code paths as a full build.
///
/// `fresh` is the fingerprint of the CURRENT pass inputs. It must equal the
/// tree's stored fingerprint for the update to run — DOM mutations the
/// subtree stamps cover are the only permitted difference. On success the
/// caller records `fresh` on the tree; on `Err` it falls back to
/// [`build_layout_tree`] and records `fresh` on that tree instead.
/// Eligibility and per-pass inputs of an incremental update, computed
/// without touching the tree. Callers can run this while the retained
/// tree is still shared (`Rc`) and only pay for `Rc::make_mut` once the
/// update is known to proceed.
pub struct UpdatePlan {
    style_dirty_roots: HashSet<NodeId>,
    style_dirty_all: bool,
    /// The fresh cascade map contains `ch` lengths and incremental layout
    /// must resolve a private copy before comparing/using box styles.
    resolve_ch: bool,
}

/// Cheap eligibility check for an incremental update. Returns `Err` when
/// the pass inputs differ from the stored fingerprint or the document is
/// in a state this crate refuses to update incrementally.
pub fn plan_update(
    tree: &LayoutTree,
    ctx: &LayoutContext<'_>,
    fresh: &LayoutFingerprint,
    prev_styles: Option<&HashMap<NodeId, ComputedStyle>>,
) -> Result<UpdatePlan, &'static str> {
    let Some(prev_fingerprint) = tree.fingerprint.clone() else {
        return Err("no fingerprint recorded on the previous pass");
    };
    // Only stable layout-environment inputs gate reuse. Style-derived hints
    // (animations, container feedback, ch/float/relative-inline summaries)
    // may flip between passes without making the tree ineligible: changed
    // styles are detected through `style_dirty_roots`, `ch` lengths are
    // resolved for the pass, and float / relative-inline interactions are
    // checked locally per reused subtree in the block child loop.
    if !prev_fingerprint.same_layout_inputs(fresh)
        || tree.has_typographic_pseudo_runs
    {
        return Err("pass inputs differ from the stored fingerprint");
    }
    let root_dom = ctx.doc.fullscreen.last().copied()
        .or_else(|| ctx.doc.document_element())
        .unwrap_or_else(|| ctx.doc.root());
    if tree.root.dom_node != Some(root_dom) || ctx.styles.get(&root_dom).is_none() {
        return Err("document root changed");
    }
    // Without a previous style map nothing can be proven unchanged: refuse
    // every wholesale subtree reuse (the caller falls back to slots-level
    // relayout, which re-lays fresh boxes through the same checks).
    let style_dirty_all = prev_styles.is_none();
    let style_dirty_roots = prev_styles.map_or(HashSet::new(), |prev| {
        style_changed_subtree_roots(prev, ctx.styles, ctx.doc)
    });
    // The cached summary only reflects the pure cascade, not sampled
    // animation values, so re-check the fresh map when it is not trusted.
    let resolve_ch = if fresh.style_checks_cached {
        fresh.has_ch_dimensions
    } else {
        ctx.styles.values().any(has_ch_dimensions)
    };
    Ok(UpdatePlan {
        style_dirty_roots,
        style_dirty_all,
        resolve_ch,
    })
}

/// Applies a previously planned incremental update to the tree in place.
pub fn apply_update(
    tree: &mut LayoutTree,
    ctx: LayoutContext<'_>,
    text_cache: Option<&mut TextLayoutCache>,
    plan: UpdatePlan,
) {
    match text_cache {
        Some(cache) => {
            let updated = cache.build_raw_with_roots(
                ctx,
                Some(&mut *tree),
                plan.style_dirty_roots,
                plan.style_dirty_all,
                plan.resolve_ch,
            );
            // Unchanged subtrees skipped their inline batches; keep every
            // cached entry so a later relayout of those subtrees stays cheap.
            cache.finish_retain(true);
            *tree = updated;
        }
        None => {
            let updated = build_with_cache(
                ctx,
                None,
                Some(&mut *tree),
                plan.style_dirty_roots,
                plan.style_dirty_all,
                plan.resolve_ch,
            );
            *tree = updated;
        }
    }
    tree.invalidate_placements();
}

pub fn update_layout_tree(
    tree: &mut LayoutTree,
    ctx: LayoutContext<'_>,
    text_cache: Option<&mut TextLayoutCache>,
    fresh: &LayoutFingerprint,
    prev_styles: Option<&HashMap<NodeId, ComputedStyle>>,
) -> Result<(), &'static str> {
    let plan = plan_update(tree, &ctx, fresh, prev_styles)?;
    apply_update(tree, ctx, text_cache, plan);
    Ok(())
}

/// Roots of subtrees containing nodes whose computed style changed since
/// `prev` (compared by shared snapshot identity). A wholesale-reused subtree
/// must not contain any of them: cascade changes outside a mutated subtree
/// (descendant combinators like `.a + main #box`) are invisible to DOM
/// stamps. Marking every ancestor of every changed node makes the reuse
/// check O(1) per child.
fn style_changed_subtree_roots(
    prev: &HashMap<NodeId, ComputedStyle>,
    fresh: &HashMap<NodeId, ComputedStyle>,
    doc: &Document,
) -> HashSet<NodeId> {
    let mut roots: HashSet<NodeId> = HashSet::new();
    for (&id, new_st) in fresh {
        let changed = match prev.get(&id) {
            Some(p) => !p.same_data(new_st),
            None => true,
        };
        if !changed {
            continue;
        }
        let mut cur = Some(id);
        while let Some(a) = cur {
            if !roots.insert(a) {
                break;
            }
            cur = doc.nodes.get(a.0).and_then(|n| n.parent);
        }
    }
    roots
}

fn build_with_cache(
    ctx: LayoutContext<'_>,
    text_cache: Option<&mut TextLayoutCache>,
    mut update: Option<&mut LayoutTree>,
    style_dirty_roots: HashSet<NodeId>,
    style_dirty_all: bool,
    resolve_ch: bool,
) -> LayoutTree {
    // Intrinsic measurement, flex/grid sizing and final box layout must
    // all see the same font metrics. Keep the original style map available
    // for a later layout after a web font has loaded. ComputedStyle is
    // shared, so only entries with ch lengths need a new style allocation.
    // Incremental passes resolve the same private copy as full builds so
    // reused boxes (whose styles were resolved on an earlier pass) compare
    // equal to the fresh cascade values.
    let mut resolved = None;
    if resolve_ch {
        for (&id, style) in ctx.styles {
            if has_ch_dimensions(style) {
                let styles = resolved.get_or_insert_with(|| ctx.styles.clone());
                resolve_ch_dimensions(ctx.fonts, styles.get_mut(&id).unwrap());
            }
        }
    }
    let mut ctx = LayoutContext {
        styles: resolved.as_ref().unwrap_or(ctx.styles),
        ..ctx
    };
    let vw = ctx.viewport_w.max(100.0);
    let vh = ctx.viewport_h.max(100.0);

    let root_dom = ctx.doc.fullscreen.last().copied()
        .or_else(||ctx.doc.document_element()).unwrap_or_else(|| ctx.doc.root());
    let mut root_style = ctx
        .styles
        .get(&root_dom)
        .cloned()
        .unwrap_or_else(|| {
            let mut style=ComputedStyle::default();
            style.display=Display::Block;
            style
        });
    if root_style.display == Display::Contents {
        root_style.display = Display::Block;
    }

    // CSS Overflow 3 §3.3. The used overflow on the propagating box is
    // visible. Clipping it to its content height would hide absolute apps
    // in otherwise empty bodies and scroll the root twice.
    let viewport_overflow = viewport_overflow_element(ctx.doc,ctx.styles).unwrap_or(root_dom);
    let (list_ordinals, pseudo_list_ordinals) =
        collect_list_item_ordinals(ctx.doc, ctx.styles, root_dom);
    let root_replaced_like = root_style.content_url.is_some()
        || ctx.doc.as_element(root_dom).is_some_and(|e| {
            matches!(
                e.tag_name.as_str(),
                "img" | "svg" | "canvas" | "video" | "audio" | "input" | "textarea"
                    | "select" | "button" | "fieldset" | "object" | "br"
            )
        });
    let fullscreen_active = !ctx.doc.fullscreen.is_empty()
        && ctx.doc.document_element() != Some(root_dom);
    let modal_dialogs = ctx.doc.modal_dialogs.clone();
    let prev_epoch = update.as_deref().map(|t| t.epoch);
    let is_update = update.is_some();
    let epoch_wrap = is_update && prev_epoch == Some(u64::MAX);
    let layout_epoch = if is_update {
        prev_epoch.unwrap_or(0).wrapping_add(1).max(1)
    } else {
        1
    };
    // Chained incremental passes without an intervening CSSOM capture share
    // one delta base and accumulate the node ids to refresh. Once the owning
    // snapshot acknowledged the previous tree, the next update starts a new
    // delta chain from that epoch.
    let (chain_base, chain_bounds_full, chain_updated, mut chain_pruned) =
        match update.as_deref() {
            // An epoch wrap is not monotonic for `fresh_epoch > base_epoch`, so
            // the next capture must start a fresh full-bounds chain.
            Some(_) if epoch_wrap => (None, true, Vec::new(), Vec::new()),
            Some(prev) if prev.capture_acknowledged() => (None, false, Vec::new(), Vec::new()),
            Some(prev) => (
                prev.capture_delta_base,
                prev.capture_bounds_full,
                prev.capture_updated.clone(),
                prev.pruned_dom_ids.clone(),
            ),
            None => (None, false, Vec::new(), Vec::new()),
        };
    let _epoch_guard = LayoutEpochGuard::enter(layout_epoch);
    let mut session = LayoutSession {
        text_cache,
        viewport_overflow,
        ctx: &mut ctx,
        intrinsic_cache: HashMap::with_capacity(256),
        inline_spaces: HashMap::new(),
        inline_insets: false,
        inline_relative_seen: 0,
        min_cache: HashMap::new(),
        static_positions: HashMap::new(),
        inline_containers: HashMap::new(),
        inline_pieces: HashMap::new(),
        outer_floats: Vec::new(),
        fragment_count: 0,
        positioned: HashMap::new(),
        flex_pass: 0,
        depth: 0,
        pending_typo: None,
        consumed_first_line: false,
        has_typographic_pseudo_runs: false,
        list_ordinals,
        pseudo_list_ordinals,
        update_pass: update.is_some(),
        prune_ids: Vec::new(),
        style_dirty_roots,
        style_dirty_all,
        root_dom,
        layout_epoch,
    };

    let mut root_box = match update.as_deref_mut() {
        // Incremental pass: re-lay the previous root box in place so its
        // unchanged descendants can be reused by the block-child loop.
        // The fresh layout assumes no visual offset is applied yet. The
        // root's own style can change without touching any DOM stamp (for
        // example an inline width edit), so adopt the fresh cascade value.
        Some(prev_tree) => {
            let mut root = std::mem::take(&mut prev_tree.root);
            root.applied_offset = (0., 0.);
            root.applied_transform = (0., 0.);
            if root.dom_node == Some(root_dom) {
                root.style = root_style.clone();
                root.is_fixed = root_style.position == ferrum_css::Position::Fixed;
                // Markers re-attach only for current list items; a root that
                // left the list keeps its stale number otherwise.
                root.list_marker = None;
                let replaced_like = root_replaced_like;
                if replaced_like {
                    // Replaced roots resolve intrinsic dimensions and return
                    // before any child cleanup; drop the old natural height.
                    root.children.clear();
                    root.text_runs.clear();
                    root.last_baseline = None;
                    root.natural_height = None;
                    root.grid_extent = [0., 0.];
                } else if matches!(
                    root_style.display,
                    Display::Flex
                        | Display::InlineFlex
                        | Display::Grid
                        | Display::InlineGrid
                        | Display::Table
                        | Display::InlineTable
                ) {
                    // Item arrangement appends to `children`; stale items from
                    // the previous pass must go (mirrors the block-child
                    // pickup cleanup in the child loop). The grid may return
                    // early without re-assigning extents.
                    root.children.clear();
                    root.text_runs.clear();
                    root.last_baseline = None;
                    root.grid_extent = [0., 0.];
                }
            }
            root
        }
        None => LayoutNode::new(Some(root_dom), root_style),
    };
    layout_block(&mut session, &mut root_box, 0.0, 0.0, vw, Rect {
        x: 0.0,
        y: 0.0,
        width: vw,
        height: vh,
    });

    let viewport = Rect { x: 0.0, y: 0.0, width: vw, height: vh };
    place_visual_box(&mut root_box, viewport, (0.,0.));
    layout_positioned(&mut session, &mut root_box, viewport, None);
    let has_typographic_pseudo_runs = session.has_typographic_pseudo_runs;
    let mut node_bounds = HashMap::new();
    let mut max_y = vh;
    record_bounds(&mut root_box, &mut node_bounds, &mut max_y, false, None);
    if fullscreen_active {
        max_y = vh;
    }
    let crate::stacking::PreparedPlan {
        steps: plan,
        static_nodes,
        dom_to_index,
    } = crate::stacking::prepare(&root_box, &modal_dialogs);

    let capture_bounds_full = !is_update || chain_bounds_full;
    let mut capture_updated = chain_updated;
    if is_update && !capture_bounds_full {
        collect_capture_updated(&root_box, layout_epoch, &mut capture_updated);
    }
    capture_updated.sort_unstable_by_key(|id| id.0);
    capture_updated.dedup();
    let mut pruned_dom_ids = std::mem::take(&mut session.prune_ids);
    if !chain_pruned.is_empty() {
        chain_pruned.extend(pruned_dom_ids);
        chain_pruned.sort_unstable_by_key(|id| id.0);
        chain_pruned.dedup();
        pruned_dom_ids = chain_pruned;
    }
    LayoutTree {
        root: root_box,
        plan,
        static_nodes,
        dom_to_index,
        modal_dialogs,
        placement_cache: std::cell::RefCell::default(),
        viewport_width: vw,
        viewport_height: vh,
        content_height: max_y,
        node_bounds,
        has_typographic_pseudo_runs,
        fingerprint: None,
        pruned_dom_ids,
        epoch: layout_epoch,
        capture_delta_base: if is_update {
            Some(chain_base.unwrap_or_else(|| prev_epoch.unwrap_or(0)))
        } else {
            None
        },
        capture_bounds_full,
        capture_updated,
        capture_ack_epoch: std::cell::Cell::new(None),
        paint_bands: Default::default(),
    }
}

/// Restores the thread-local layout epoch when a layout pass ends.
struct LayoutEpochGuard(u64);

impl LayoutEpochGuard {
    fn enter(epoch: u64) -> Self {
        Self(set_active_layout_epoch(epoch))
    }
}

impl Drop for LayoutEpochGuard {
    fn drop(&mut self) {
        set_active_layout_epoch(self.0);
    }
}

/// Collects DOM ids owned by boxes laid out from scratch in `epoch` and
/// reused subtrees that were translated during this pass, skipping unchanged
/// wholesale-reused element subtrees.
fn collect_capture_updated(node: &LayoutNode, epoch: u64, out: &mut Vec<NodeId>) {
    let fresh = node.fresh_epoch == epoch || node.dom_node.is_none();
    let moved = node.moved_epoch == epoch;
    if !fresh && !moved {
        return;
    }
    if let Some(id) = node.dom_node {
        out.push(id);
    }
    for &(id, _) in &node.inline_boxes {
        out.push(id);
    }
    for child in &node.children {
        collect_capture_updated(child, epoch, out);
    }
}

impl LayoutTree {
    /// Read-only view of the laid-out root node. Structural edits stay
    /// crate-private so every tree change reaches `invalidate_placements`.
    pub fn root(&self) -> &LayoutNode {
        &self.root
    }

    /// Whether this tree's root box belongs to the document's current layout
    /// root (guards deferred paint patches against stale trees/roots).
    pub fn root_matches_document(&self, doc: &Document) -> bool {
        self.root.dom_node == Some(layout_root_dom(doc))
    }

    /// A new wheel impulse may move this surface without a hit test only if
    /// there is a single scroll root and all fixed layers are independently
    /// replayable foreground groups. Never split an effects group.
    pub fn independent_root_plane(&self, scroll: (f32, f32), zoom: f32,
        targets: &std::collections::HashSet<NodeId>) -> bool {
        self.root_planes_fit(scroll, zoom, Some(targets))
    }

    /// Replay a stationary top band above an independently scrolling surface.
    /// The caller has already hit-tested both wheel directions at the one
    /// point allowed to continue the gesture. An unrelated scrollport does
    /// not move relative to its own parent.
    pub fn fixed_header_rows(&self, scroll: (f32, f32), zoom: f32) -> Option<u32> {
        if !self.root_planes_fit(scroll, zoom, None) {
            return None;
        }
        let rects = self.fixed_and_sticky_viewport_rects(scroll.0 / zoom, scroll.1 / zoom, None)?;
        let bottom = rects.iter().map(Rect::bottom).fold(0.0, f32::max);
        (bottom <= self.viewport_height / 3.0).then(|| (bottom * zoom).ceil() as u32)
    }

    fn root_planes_fit(&self, scroll: (f32, f32), zoom: f32,
        targets: Option<&std::collections::HashSet<NodeId>>) -> bool {
        let placed = self.placements(scroll.0 / zoom, scroll.1 / zoom, None);
        let mut roots = 0;
        for (idx, sn) in self.static_nodes.iter().enumerate() {
            if (targets.is_some() && sn.wheel_scroll_y && sn.scroll_limits.1 != 0.) || sn.position == Position::Sticky
                || sn.is_top_layer
            {
                return false;
            }
            let target = targets.is_some_and(|ids| sn.dom_node.is_some_and(|id| ids.contains(&id)));
            if target && !placed.item(idx).fixed { return false; }
            if sn.position != Position::Fixed { continue; }
            // A transform can make a fixed-position descendant part of the
            // containing block's plane. It needs no independent split when
            // it stays on that plane together with its parent.
            if targets.is_none() && let Some(cb) = sn.fixed_cb
                && placed.item(idx).fixed == placed.item(cb).fixed
                && sn.parent.is_some_and(|p| placed.item(p).fixed == placed.item(idx).fixed)
            {
                continue;
            }
            if (targets.is_some() && !target) || sn.fixed_cb.is_some() { return false; }
            roots += 1;
            let mut ancestor = sn.parent;
            while let Some(parent) = ancestor {
                let p = &self.static_nodes[parent];
                if p.opacity != 1. || p.has_filter || p.has_transform || p.has_shape_clip
                    || p.has_self_clip || p.has_overflow_hidden
                    || placed.node(parent).style.mask_gradients.is_some()
                {
                    return false;
                }
                ancestor = p.parent;
            }
        }
        if roots == 0 { return targets.is_none_or(|ids| ids.is_empty()); }
        let mut foreground = false;
        for step in &self.plan {
            if targets.is_none() {
                let item = placed.item(step.index);
                let node = placed.node(step.index);
                if item.opacity == 0. || node.style.visibility_hidden { continue; }
                if item.fixed && (item.clip.width <= 0. || item.clip.height <= 0.
                    || !Self::node_paints_itself(node)) { continue; }
            }
            if placed.item(step.index).fixed {
                foreground = true;
            } else if foreground && Self::node_paints_itself(placed.node(step.index)) {
                // Box backgrounds precede the overlay. A later empty text
                // phase of that same box does not paint over it.
                use crate::stacking::Phase;
                let node = placed.node(step.index);
                let paints = match step.phase {
                    Phase::Text => !node.text_runs.is_empty() || node.list_marker.is_some(),
                    Phase::Outline => node.style.outline_visible,
                    Phase::Scrollbar => node.overlay_scrollbars(self.static_nodes[step.index].scroll_limits) != (false, false),
                    _ => true,
                };
                if paints { return false; }
            }
        }
        foreground || targets.is_none()
    }

    /// Verify the area of a compositor sample. Traverse in placement order so
    /// a transform covers *all* descendants, even boxes without DOM IDs. On
    /// capture also reject any omitted paint that could be uncovered later.
    pub fn motion_regions_fit(
        &self,
        scroll: (f32, f32),
        zoom: f32,
        regions: &[Rect],
        targets: &std::collections::HashSet<NodeId>,
        retained: impl Fn(NodeId) -> bool,
    ) -> bool {
        self.motion_regions_fit_in(None, scroll, zoom, regions, targets, retained)
    }

    /// During capture we can distinguish a plain spacer from a replaced
    /// leaf whose bitmap is invisible to the layout style. A detached
    /// compositor sample does not use or retain the original document.
    pub fn motion_regions_fit_in(
        &self,
        doc: Option<&Document>,
        scroll: (f32, f32),
        zoom: f32,
        regions: &[Rect],
        targets: &std::collections::HashSet<NodeId>,
        retained: impl Fn(NodeId) -> bool,
    ) -> bool {
        let placed = self.placements(scroll.0 / zoom, scroll.1 / zoom, None);
        let mut moving = vec![false; placed.len()];
        for (i, sn) in self.static_nodes.iter().enumerate() {
            let node = placed.node(i);
            let active = sn.parent.is_some_and(|p| moving[p])
                || node.dom_node.is_some_and(|id| targets.contains(&id));
            moving[i] = active;
            let item = placed.item(i);
            let represented = node.dom_node.is_some_and(&retained);
            if active && (sn.has_filter || sn.has_outset_paint || !node.text_runs.is_empty()) {
                return false;
            }
            if !active && (item.opacity <= 0.002 || node.style.visibility_hidden) {
                continue;
            }
            if item.clip.width <= 0. || item.clip.height <= 0. {
                continue;
            }
            let clip = item.plane_parent.map_or(item.clip, |p| {
                crate::stacking::mapped(item.clip, placed.item(p).world)
            });
            let check = |mut r: Rect, pad: f32| {
                r.x -= item.x_scroll + pad;
                r.y -= item.y_scroll + pad;
                r.width += 2. * pad;
                r.height += 2. * pad;
                // Empty layout sentinels have no ink. Apply antialiasing
                // padding only after intersecting a nonempty painted box.
                if r.width <= 0. || r.height <= 0. {
                    return true;
                }
                let r = crate::stacking::mapped(r, item.world);
                if r.right() <= clip.x || r.bottom() <= clip.y
                    || r.x >= clip.right() || r.y >= clip.bottom()
                {
                    return true;
                }
                let x0 = (r.x.max(clip.x) * zoom - 1.).max(0.);
                let y0 = (r.y.max(clip.y) * zoom - 1.).max(0.);
                let x1 = (r.right().min(clip.right()) * zoom + 1.).min(self.viewport_width * zoom);
                let y1 = (r.bottom().min(clip.bottom()) * zoom + 1.).min(self.viewport_height * zoom);
                if x0 >= x1 || y0 >= y1 { return true; }
                if active {
                    regions.iter().any(|area| x0 >= area.x && y0 >= area.y
                        && x1 <= area.right() && y1 <= area.bottom())
                } else {
                    !regions.iter().any(|area| x0 < area.right() && y0 < area.bottom()
                        && x1 > area.x && y1 > area.y)
                }
            };
            if active {
                if !check(sn.border_box, 0.) { return false; }
                continue;
            }
            // Text runs and markers are not copied even on retained ancestors.
            if let Some(mut text) = node.text_bounds {
                text.x -= item.local_x;
                text.y -= item.local_y;
                let pad = node.style.text_shadow.map_or(4., |(x,y,_)| 4. + x.abs().max(y.abs()));
                if !check(text, pad) { return false; }
            }
            if node.list_marker_rect().is_some_and(|r| !check(r, 4.)) { return false; }
            if represented || !Self::node_paints_itself(node) { continue; }
            if node.children.is_empty() && node.pseudo_origin.is_none()
                && node.style.box_shadows.is_empty() && !node.style.outline_visible
                && !Self::node_has_paint(node)
                && let Some(id) = node.dom_node
                && let Some(el) = doc.and_then(|d| d.as_element(id))
                && el.namespace == ferrum_html::Namespace::Html
                && matches!(el.tag_name.as_str(), "div" | "span" | "section")
                && node.overlay_scrollbars(sn.scroll_limits) == (false,false)
            {
                continue;
            }
            let mut pad = 0.0_f32;
            if node.style.outline_visible {
                pad = node.style.outline_width + node.style.outline_offset.max(0.) + 2.;
            }
            for shadow in &node.style.box_shadows {
                if !shadow.inset {
                    pad = pad.max(shadow.offset_x.abs().max(shadow.offset_y.abs())
                        + shadow.spread.max(0.) + shadow.blur * 1.6 + 2.);
                }
            }
            if let Some(filters) = &node.style.filters {
                for filter in filters.iter() {
                    use ferrum_css::effects::Effect;
                    pad += match filter {
                        Effect::Shadow { x, y, sigma, .. } => x.abs() + y.abs() + 3. * sigma + 2.,
                        Effect::Blur(sigma) => 3. * sigma + 2.,
                        _ => 0.,
                    };
                }
            }
            if !check(sn.border_box, pad) { return false; }
        }
        true
    }

    /// Rebuild paint order and placement indices for a reduced, already
    /// positioned set of boxes. The original tree stays in use for input.
    pub fn paint_fragment(&self, mut root: LayoutNode) -> Self {
        let mut node_bounds = HashMap::new();
        let mut extent = self.viewport_height;
        record_bounds(&mut root, &mut node_bounds, &mut extent, false, None);
        let prepared = crate::stacking::prepare(&root, &[]);
        Self {
            root,
            plan: prepared.steps,
            static_nodes: prepared.static_nodes,
            dom_to_index: prepared.dom_to_index,
            modal_dialogs: Vec::new(),
            placement_cache: Default::default(),
            viewport_width: self.viewport_width,
            viewport_height: self.viewport_height,
            content_height: self.content_height,
            node_bounds,
            has_typographic_pseudo_runs: false,
            fingerprint: None,
            pruned_dom_ids: Vec::new(),
            epoch: self.epoch,
            capture_delta_base: None,
            capture_bounds_full: true,
            capture_updated: Vec::new(),
            capture_ack_epoch: std::cell::Cell::new(None),
            paint_bands: Default::default(),
        }
    }
}

/// Returns `true` when changing a node's style from `old` to `new` cannot
/// alter box geometry, text wrapping, overflow scrolling, transforms, or
/// generated pseudo-boxes — allowing an in-place paint-only tree update.
pub fn is_paint_only_change(old: &ComputedStyle, new: &ComputedStyle) -> bool {
    is_paint_only_change_inner(old, new, false)
}

/// Like [`is_paint_only_change`], but also permits changes in `motion`
/// (`transition` / `animation` declarations reconciled by `sample_animations_for_nodes`)
/// and layer-only `transform` value updates whose `transforms.active()` containing-block
/// status did not flip — allowing in-place `update_layers` + `update_paint_styles`
/// without rebuilding the layout tree.
pub fn is_paint_or_layer_only_change(old: &ComputedStyle, new: &ComputedStyle) -> bool {
    is_paint_only_change_inner(old, new, true)
}

fn paint_debug_enabled() -> bool {
    static ONCE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ONCE.get_or_init(|| std::env::var_os("FERRUM_PAINT_DEBUG").is_some())
}

fn report_paint_mismatch(field: &'static str, old: &ComputedStyle, new: &ComputedStyle) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SEEN: AtomicUsize = AtomicUsize::new(0);
    if SEEN.fetch_add(1, Ordering::Relaxed) < 6 {
        eprintln!(
            "[paint-debug] not paint-only: {field} old.display={:?} new.display={:?} old.color={:?} new.color={:?} old.custom_changed={}",
            old.display,
            new.display,
            old.color,
            new.color,
            old.custom_props != new.custom_props
        );
    }
}

fn is_paint_only_change_inner(
    old: &ComputedStyle,
    new: &ComputedStyle,
    allow_motion_and_layer_transform: bool,
) -> bool {
    if std::ptr::eq(&**old, &**new) {
        return true;
    }
    macro_rules! check {
        ($label:literal, $cond:expr) => {
            if !$cond {
                if paint_debug_enabled() {
                    report_paint_mismatch($label, old, new);
                }
                return false;
            }
        };
    }
    if allow_motion_and_layer_transform {
        check!(
            "transforms.active",
            old.transforms.active() == new.transforms.active()
        );
    } else {
        check!("transforms", old.transforms == new.transforms);
    }
    if !allow_motion_and_layer_transform {
        check!("motion", old.motion == new.motion);
    }
    check!("display", old.display == new.display);
    check!(
        "original_display_inline",
        old.original_display_inline == new.original_display_inline
    );
    // `own_text_props` only records explicit text-property provenance for
    // `::first-line`/`::first-letter` application. Without typographic
    // pseudo runs it has no geometric effect; callers seeing such runs check
    // the bits separately (`LayoutTree::has_typographic_pseudo_runs`).
    check!("box_sizing", old.box_sizing == new.box_sizing);
    check!("position", old.position == new.position);
    check!("top", old.top == new.top);
    check!("right", old.right == new.right);
    check!("bottom", old.bottom == new.bottom);
    check!("left", old.left == new.left);
    check!("z_index", old.z_index == new.z_index);
    check!("has_z_index", old.has_z_index == new.has_z_index);
    check!("isolate", old.isolate == new.isolate);
    check!(
        "stacking_context_flags",
        old.stacking_context_flags() == new.stacking_context_flags()
    );
    check!("float", old.float == new.float);
    check!("clear", old.clear == new.clear);
    check!("width", old.width == new.width);
    check!("min_width", old.min_width == new.min_width);
    check!("max_width", old.max_width == new.max_width);
    check!("height", old.height == new.height);
    check!("min_height", old.min_height == new.min_height);
    check!("max_height", old.max_height == new.max_height);
    check!("margin_top", old.margin_top == new.margin_top);
    check!("margin_right", old.margin_right == new.margin_right);
    check!("margin_bottom", old.margin_bottom == new.margin_bottom);
    check!("margin_left", old.margin_left == new.margin_left);
    check!("padding_top", old.padding_top == new.padding_top);
    check!("padding_right", old.padding_right == new.padding_right);
    check!("padding_bottom", old.padding_bottom == new.padding_bottom);
    check!("padding_left", old.padding_left == new.padding_left);
    check!(
        "border_top_width",
        old.border_top_width == new.border_top_width
    );
    check!(
        "border_right_width",
        old.border_right_width == new.border_right_width
    );
    check!(
        "border_bottom_width",
        old.border_bottom_width == new.border_bottom_width
    );
    check!(
        "border_left_width",
        old.border_left_width == new.border_left_width
    );
    check!("vertical_align", old.vertical_align == new.vertical_align);
    check!("overflow_x", old.overflow_x == new.overflow_x);
    check!("overflow_y", old.overflow_y == new.overflow_y);
    check!("overflow_hidden", old.overflow_hidden == new.overflow_hidden);
    check!(
        "overflow_y_scrollable",
        old.overflow_y_scrollable == new.overflow_y_scrollable
    );
    check!("line_clamp", old.line_clamp == new.line_clamp);
    check!(
        "text_overflow_ellipsis",
        old.text_overflow_ellipsis == new.text_overflow_ellipsis
    );
    check!("font_family", old.font_family == new.font_family);
    check!("font_size", old.font_size == new.font_size);
    check!("font_weight", old.font_weight == new.font_weight);
    check!("font_features", old.font_features == new.font_features);
    check!("italic", old.italic == new.italic);
    check!("line_height", old.line_height == new.line_height);
    check!("letter_spacing", old.letter_spacing == new.letter_spacing);
    check!("text_align", old.text_align == new.text_align);
    check!("direction_rtl", old.direction_rtl == new.direction_rtl);
    check!("unicode_bidi", old.unicode_bidi == new.unicode_bidi);
    check!("text_transform", old.text_transform == new.text_transform);
    check!("white_space", old.white_space == new.white_space);
    check!(
        "text_wrap_balance",
        old.text_wrap_balance == new.text_wrap_balance
    );
    check!("word_break", old.word_break == new.word_break);
    check!("overflow_wrap", old.overflow_wrap == new.overflow_wrap);
    check!("hyphens", old.hyphens == new.hyphens);
    check!("line_break", old.line_break == new.line_break);
    check!("writing_mode", old.writing_mode == new.writing_mode);
    check!("text_orientation", old.text_orientation == new.text_orientation);
    check!("scroll_snap_type", old.scroll_snap_type == new.scroll_snap_type);
    check!(
        "scroll_snap_align",
        old.scroll_snap_align_block == new.scroll_snap_align_block
            && old.scroll_snap_align_inline == new.scroll_snap_align_inline
    );
    check!(
        "scroll_snap_stop",
        old.scroll_snap_stop_always == new.scroll_snap_stop_always
    );
    check!(
        "scroll_padding",
        old.scroll_padding_top == new.scroll_padding_top
            && old.scroll_padding_right == new.scroll_padding_right
            && old.scroll_padding_bottom == new.scroll_padding_bottom
            && old.scroll_padding_left == new.scroll_padding_left
    );
    check!(
        "scroll_margin",
        old.scroll_margin_top == new.scroll_margin_top
            && old.scroll_margin_right == new.scroll_margin_right
            && old.scroll_margin_bottom == new.scroll_margin_bottom
            && old.scroll_margin_left == new.scroll_margin_left
    );
    check!(
        "overscroll_behavior",
        old.overscroll_behavior_x == new.overscroll_behavior_x
            && old.overscroll_behavior_y == new.overscroll_behavior_y
    );
    check!("container_type", old.container_type == new.container_type);
    check!("container_name", old.container_name == new.container_name);
    check!("flex_direction", old.flex_direction == new.flex_direction);
    check!("flex_wrap", old.flex_wrap == new.flex_wrap);
    check!(
        "justify_content",
        old.justify_content == new.justify_content
    );
    check!("align_content", old.align_content == new.align_content);
    check!("align_items", old.align_items == new.align_items);
    check!("justify_items", old.justify_items == new.justify_items);
    check!("justify_self", old.justify_self == new.justify_self);
    check!("align_self", old.align_self == new.align_self);
    check!("flex_grow", old.flex_grow == new.flex_grow);
    check!("flex_shrink", old.flex_shrink == new.flex_shrink);
    check!("flex_basis", old.flex_basis == new.flex_basis);
    check!("order", old.order == new.order);
    check!("row_gap", old.row_gap == new.row_gap);
    check!("column_gap", old.column_gap == new.column_gap);
    check!("multicol", old.multicol == new.multicol);
    check!(
        "grid_template_columns",
        old.grid_template_columns == new.grid_template_columns
    );
    check!(
        "grid_template_rows",
        old.grid_template_rows == new.grid_template_rows
    );
    check!(
        "grid_col_line_names",
        old.grid_col_line_names == new.grid_col_line_names
    );
    check!(
        "grid_row_line_names",
        old.grid_row_line_names == new.grid_row_line_names
    );
    check!(
        "grid_auto_fit_min",
        old.grid_auto_fit_min == new.grid_auto_fit_min
    );
    check!(
        "grid_auto_flow_column",
        old.grid_auto_flow_column == new.grid_auto_flow_column
    );
    check!(
        "grid_auto_flow_dense",
        old.grid_auto_flow_dense == new.grid_auto_flow_dense
    );
    check!(
        "grid_auto_columns",
        old.grid_auto_columns == new.grid_auto_columns
    );
    check!("grid_auto_rows", old.grid_auto_rows == new.grid_auto_rows);
    check!(
        "grid_template_areas",
        old.grid_template_areas == new.grid_template_areas
    );
    check!("grid_column", old.grid_column == new.grid_column);
    check!("grid_row", old.grid_row == new.grid_row);
    check!(
        "list_style_type",
        old.list_style_type == new.list_style_type
    );
    check!(
        "border_collapse",
        old.border_collapse == new.border_collapse
    );
    check!("border_spacing", old.border_spacing == new.border_spacing);
    check!(
        "border_spacing_y",
        old.border_spacing_y == new.border_spacing_y
    );
    check!("table_fixed", old.table_fixed == new.table_fixed);
    check!("caption_bottom", old.caption_bottom == new.caption_bottom);
    check!("cell_align", old.cell_align == new.cell_align);
    check!("before_content", old.before_content == new.before_content);
    check!("after_content", old.after_content == new.after_content);
    check!(
        "before_out_of_flow",
        old.before_out_of_flow == new.before_out_of_flow
    );
    check!(
        "after_out_of_flow",
        old.after_out_of_flow == new.after_out_of_flow
    );
    check!("before_block", old.before_block == new.before_block);
    check!("after_block", old.after_block == new.after_block);
    check!(
        "after_positioned",
        old.after_positioned == new.after_positioned
    );
    check!("aspect_ratio", old.aspect_ratio == new.aspect_ratio);
    check!("width_intrinsic", old.width_intrinsic == new.width_intrinsic);
    check!(
        "min_width_intrinsic",
        old.min_width_intrinsic == new.min_width_intrinsic
    );
    check!(
        "max_width_intrinsic",
        old.max_width_intrinsic == new.max_width_intrinsic
    );
    check!(
        "height_intrinsic",
        old.height_intrinsic == new.height_intrinsic
    );
    check!(
        "min_height_intrinsic",
        old.min_height_intrinsic == new.min_height_intrinsic
    );
    check!(
        "max_height_intrinsic",
        old.max_height_intrinsic == new.max_height_intrinsic
    );
    check!(
        "flex_basis_intrinsic",
        old.flex_basis_intrinsic == new.flex_basis_intrinsic
    );
    check!("sizing_fns", old.sizing_fns == new.sizing_fns);
    check!("clip_rect", old.clip_rect == new.clip_rect);
    check!("clip_inset", old.clip_inset == new.clip_inset);
    check!("clip_path", old.clip_path == new.clip_path);
    check!("has_mask_image", old.has_mask_image == new.has_mask_image);
    check!("mask_image_url", old.mask_image_url == new.mask_image_url);
    check!(
        "background_image_url",
        old.background_image_url == new.background_image_url
    );
    check!(
        "background_layers.len",
        old.background_layers.len() == new.background_layers.len()
    );
    check!(
        "background_image_urls",
        old.background_image_urls() == new.background_image_urls()
    );
    check!("content_url", old.content_url == new.content_url);
    check!("filters", old.filters == new.filters);
    check!("backdrop_filters", old.backdrop_filters == new.backdrop_filters);
    check!("has_backdrop_filter", old.has_backdrop_filter == new.has_backdrop_filter);
    check!("scrollbar_width", old.scrollbar_width == new.scrollbar_width);
    check!("scrollbar_color", old.scrollbar_color == new.scrollbar_color);
    check!("scrollbar_gutter", old.scrollbar_gutter == new.scrollbar_gutter);
    check!("webkit_scrollbar", old.webkit_scrollbar == new.webkit_scrollbar);
    check!("color_scheme", old.color_scheme == new.color_scheme);
    check!("first_letter", old.first_letter == new.first_letter);
    check!("first_line", old.first_line == new.first_line);
    if (old.first_letter.is_some() || old.first_line.is_some()) && old != new {
        if paint_debug_enabled() {
            report_paint_mismatch("typographic_pseudo_diff", old, new);
        }
        return false;
    }
    true
}

/// Area slack (in squared CSS or device pixels) permitted when coalescing
/// touching dirty rects so L-shaped app shells (top navbar + left sidebar)
/// never merge into a 100%-viewport bounding box.
const DIRTY_RECT_MERGE_AREA_SLACK: f64 = 16_384.0;

/// Analysis of `position: fixed` and `position: sticky` layers for vertical
/// scroll-blit:
/// - `scroll_subrect`: viewport CSS-pixel sub-rect to shift with `scroll_rect_y`,
///   trimmed inward to exclude stationary opaque edge-pinned `position: fixed` bars
///   that have no non-fixed/sticky layers painting above them.
/// - `overlay_rects`: remaining fixed/sticky viewport CSS-pixel dirty rects.
#[derive(Clone, Debug, PartialEq)]
pub struct ScrollBlitFixedPlan {
    pub scroll_subrect: Rect,
    pub overlay_rects: Vec<Rect>,
}

/// Result of inspecting a single vertical inner `overflow: auto/scroll` container
/// for in-place `Painter::scroll_rect_y` eligibility.
#[derive(Clone, Copy, Debug)]
pub struct InnerScrollBlitSpec {
    /// Clipped padding-box rect in viewport CSS pixels.
    pub port_rect: Rect,
    /// Unclipped padding-box right edge in viewport CSS pixels (for overlay scrollbar exclusion).
    pub unclipped_right: f32,
    /// Unclipped padding-box bottom edge in viewport CSS pixels (for overlay scrollbar exclusion).
    pub unclipped_bottom: f32,
    /// Top rounded-corner inset (CSS px) to exclude from `scroll_rect_y` and repaint.
    pub top_radius: f32,
    /// Bottom rounded-corner inset (CSS px) to exclude from `scroll_rect_y` and repaint.
    pub bottom_radius: f32,
    /// Whether `Phase::Scrollbar` can draw a vertical overlay scrollbar inside the right edge.
    pub has_vertical_scrollbar: bool,
    /// Whether `Phase::Scrollbar` can draw a horizontal overlay scrollbar inside the bottom edge.
    pub has_horizontal_scrollbar: bool,
}

impl LayoutTree {
    pub fn has_typographic_pseudo_runs(&self) -> bool {
        self.has_typographic_pseudo_runs
    }

    /// Returns `true` when any changed node styles a text run carrying
    /// `::first-line` or `::first-letter` overrides (requiring relayout so
    /// paint-only updates neither drop nor leave stale typographic pseudo styles).
    pub fn affects_typographic_pseudo_runs(&self, changed: &HashMap<NodeId, ComputedStyle>) -> bool {
        if !self.has_typographic_pseudo_runs || changed.is_empty() {
            return false;
        }
        fn visit(node: &LayoutNode, changed: &HashMap<NodeId, ComputedStyle>) -> bool {
            if node
                .text_runs
                .iter()
                .any(|run| run.has_typographic_pseudo && changed.contains_key(&run.style_node))
            {
                return true;
            }
            node.children.iter().any(|c| visit(c, changed))
        }
        visit(&self.root, changed)
    }

    /// Apply paint-only style updates (e.g. `:hover` color/background/underline/opacity)
    /// directly onto the existing `LayoutTree` without running layout.
    pub fn update_paint_styles(&mut self, changed: &HashMap<NodeId, ComputedStyle>) {
        self.update_paint_styles_inner(changed, None);
    }

    /// Like [`Self::update_paint_styles`], but skips subtrees that cannot own a
    /// changed box when the changed set is small: every box touched by a
    /// changed style is either the changed DOM node itself or one of its DOM
    /// ancestors (a text run lives on the nearest block box, which is such an
    /// ancestor). Shadow trees, `display: contents` flattening, changed ids
    /// missing from the document snapshot and chains deeper than 512 nodes
    /// keep the flat-parent assumption unsafe and fall back to the full walk.
    pub fn update_paint_styles_pruned(
        &mut self,
        doc: &Document,
        changed: &HashMap<NodeId, ComputedStyle>,
    ) {
        if changed.is_empty() {
            return;
        }
        let prune = self.paint_style_prune_set(doc, changed);
        self.update_paint_styles_inner(changed, prune.as_ref());
    }

    /// Returns the DOM nodes whose layout boxes may need paint-style patches
    /// for `changed`, or `None` when the pruned walk is unsafe and the caller
    /// must perform the full tree walk. Exposed crate-wide so tests can assert
    /// that pruning actually engages (and falls back) for each tree shape.
    pub(crate) fn paint_style_prune_set(
        &self,
        doc: &Document,
        changed: &HashMap<NodeId, ComputedStyle>,
    ) -> Option<HashSet<NodeId>> {
        let flat_unsafe = doc.has_shadow_trees()
            || changed.values().any(|style| style.display == Display::Contents);
        if flat_unsafe
            || self.root.dom_node != Some(layout_root_dom(doc))
            || changed.len().saturating_mul(8) >= self.dom_to_index.len()
        {
            return None;
        }
        let mut set: HashSet<NodeId> =
            HashSet::with_capacity(changed.len().saturating_mul(4).max(8));
        for &id in changed.keys() {
            if !doc.is_alive(id) {
                return None;
            }
            let mut cur = Some(id);
            let mut depth = 0usize;
            while let Some(node) = cur {
                if !set.insert(node) {
                    break;
                }
                depth += 1;
                if depth > 512 {
                    return None;
                }
                cur = doc.nodes.get(node.0).and_then(|n| n.parent);
            }
        }
        Some(set)
    }

    fn update_paint_styles_inner(
        &mut self,
        changed: &HashMap<NodeId, ComputedStyle>,
        prune: Option<&HashSet<NodeId>>,
    ) {
        if changed.is_empty() {
            return;
        }
        // The traversal writes into the node tree, which would invalidate the
        // shared-reference provenance of the cached placement node pointers.
        self.invalidate_placement_nodes();
        fn visit(
            node: &mut LayoutNode,
            changed: &HashMap<NodeId, ComputedStyle>,
            prune: Option<&HashSet<NodeId>>,
            stacking_changed: &mut bool,
        ) {
            if let Some(set) = prune {
                let anchor = node
                    .dom_node
                    .or_else(|| node.pseudo_origin.map(PseudoOrigin::owner));
                if let Some(id) = anchor
                    && !set.contains(&id)
                {
                    return;
                }
            }
            let node_dom = node.dom_node;
            let node_style = node_dom.and_then(|id| changed.get(&id));
            if let Some(st) = node_style {
                if (node.style.opacity - st.opacity).abs() > 1e-4
                    || node.style.border_radius != st.border_radius
                    || node.style.border_radius_len != st.border_radius_len
                    || node.style.clip_path != st.clip_path
                    || node.style.clip_inset != st.clip_inset
                    || node.style.box_shadows.len() != st.box_shadows.len()
                    || node.style.outline_visible != st.outline_visible
                    || (node.style.outline_width - st.outline_width).abs() > 1e-4
                    || (node.style.outline_offset - st.outline_offset).abs() > 1e-4
                    || node.style.filters != st.filters
                    || node.style.backdrop_filters != st.backdrop_filters
                    || node.style.scrollbar_width != st.scrollbar_width
                    || node.style.scrollbar_color != st.scrollbar_color
                    || node.style.scrollbar_gutter != st.scrollbar_gutter
                    || node.style.webkit_scrollbar != st.webkit_scrollbar
                    || node.style.color_scheme != st.color_scheme
                    // Band simplicity depends on whether a gradient mask or
                    // text shadow is present; keep the band index consistent.
                    || node.style.mask_gradients.is_none() != st.mask_gradients.is_none()
                    || node.style.text_shadow.is_none() != st.text_shadow.is_none()
                    || node.style.progress_webkit != st.progress_webkit
                    || node.style.meter_webkit != st.meter_webkit
                    || node.style.stacking_context_flags() != st.stacking_context_flags()
                {
                    *stacking_changed = true;
                }
                // Preserve root viewport overflow propagation cleared during layout.
                let keep_overflow_hidden = node.style.overflow_hidden;
                let keep_overflow_scroll = node.style.overflow_y_scrollable;
                node.style = st.clone();
                if node.style.overflow_hidden != keep_overflow_hidden {
                    node.style.overflow_hidden = keep_overflow_hidden;
                }
                if node.style.overflow_y_scrollable != keep_overflow_scroll {
                    node.style.overflow_y_scrollable = keep_overflow_scroll;
                }
            }
            for run in &mut node.text_runs {
                if run.has_typographic_pseudo {
                    continue;
                }
                let st = if Some(run.style_node) == node_dom {
                    node_style
                } else {
                    changed.get(&run.style_node)
                };
                if let Some(st) = st {
                    if run.style.same_data(st) {
                        continue;
                    }
                    let bg_changed = run.style.background_color != st.background_color;
                    // Preserve the line-resolved bidi direction assigned during layout.
                    // Writing through `ComputedStyle` clones its `Arc` payload, so only
                    // touch the field when it actually differs.
                    let keep_rtl = run.style.direction_rtl;
                    run.style = st.clone();
                    if run.style.direction_rtl != keep_rtl {
                        run.style.direction_rtl = keep_rtl;
                    }
                    if bg_changed && Some(run.style_node) != node_dom {
                        run.inline_bg = if st.background_color.a > 0 {
                            Some(st.background_color.to_rgba_array())
                        } else {
                            None
                        };
                    }
                }
            }
            for c in &mut node.children {
                visit(c, changed, prune, stacking_changed);
            }
        }
        let mut stacking_changed = false;
        visit(&mut self.root, changed, prune, &mut stacking_changed);
        if stacking_changed {
            let prepared = crate::stacking::prepare(&self.root, &self.modal_dialogs);
            self.plan = prepared.steps;
            self.static_nodes = prepared.static_nodes;
            self.dom_to_index = prepared.dom_to_index;
            self.invalidate_placements();
        }
    }

    /// True when a layout node can paint visible pixels in its own box (background,
    /// border, shadow, mask, replaced content, text, marker, filter). Used to skip
    /// transparent fixed/sticky layout wrappers in dirty-rect tracking.
    fn node_paints_itself(ln: &LayoutNode) -> bool {
        Self::node_has_paint(ln)
            || (!ln.style.visibility_hidden && ln.children.is_empty() && ln.dom_node.is_some())
    }

    fn node_has_paint(ln: &LayoutNode) -> bool {
        let st = &ln.style;
        if st.visibility_hidden {
            return false;
        }
        if st.filters.is_some() || st.backdrop_filters.is_some() {
            return true;
        }
        if st.box_shadows.iter().any(|sh| !sh.inset) {
            return true;
        }
        if st.background_color.a > 0
            || st.background_image_url.is_some()
            || st.background_gradient.is_some()
            || st
                .background_layers
                .iter()
                .any(|l| !matches!(l.image, ferrum_css::BackgroundLayerImage::None))
            || st.mask_image_url.is_some()
            || st.content_url.is_some()
        {
            return true;
        }
        if st.border_top_width > 0.05
            || st.border_right_width > 0.05
            || st.border_bottom_width > 0.05
            || st.border_left_width > 0.05
        {
            return true;
        }
        if ln.list_marker.is_some() || !ln.text_runs.is_empty() {
            return true;
        }
        false
    }

    /// Collects conservative viewport CSS-pixel bounding rects of every
    /// `position: fixed` or `position: sticky` subtree (expanded for box-shadows,
    /// CSS filter halos and markers) at `(scroll_x, scroll_y)` so scroll-blit can
    /// repaint their old shifted ghosts and new positions cleanly.
    /// Returns `None` only if an unsafe fixed/sticky condition requires a full repaint.
    pub fn fixed_and_sticky_viewport_rects(
        &self,
        scroll_x: f32,
        scroll_y: f32,
        elem_scroll_y: Option<&dyn ElementScroll>,
    ) -> Option<Vec<Rect>> {
        let placed = self.placements(scroll_x, scroll_y, elem_scroll_y);
        self.collect_fixed_and_sticky_rects(&placed, None)
    }

    fn collect_fixed_and_sticky_rects(
        &self,
        placed: &crate::stacking::PlacedView<'_>,
        trimmed_subrect: Option<Rect>,
    ) -> Option<Vec<Rect>> {
        let n = self.static_nodes.len();
        let mut in_sticky = vec![false; n];
        let mut rects: Vec<Rect> = Vec::new();
        for (idx, sn) in self.static_nodes.iter().enumerate() {
            let parent_sticky = sn.parent.is_some_and(|p| in_sticky[p]);
            let ln = placed.node(idx);
            let is_active_sticky = sn.position == Position::Sticky
                && (ln.style.top != LengthVal::Auto || ln.style.bottom != LengthVal::Auto);
            let sticky = parent_sticky || is_active_sticky;
            in_sticky[idx] = sticky;
            let item = placed.item(idx);
            // `extra_y` also carries ancestor inner element-scroll offsets; only
            // position:fixed/sticky subtrees need ghost repainting during scroll-blit.
            if !item.fixed && !sticky {
                continue;
            }
            if item.opacity <= 0.002 || item.clip.width <= 0.0 || item.clip.height <= 0.0 {
                continue;
            }
            // Transparent fixed/sticky layout wrappers (e.g. a full-viewport modal
            // overlay) don't paint any pixels themselves; including their giant border
            // box would turn every scroll-blit into a full-viewport repaint. Their
            // descendants are visited independently and contribute their own tight rects.
            if !Self::node_paints_itself(ln) && item.opacity >= 0.999 && !sn.has_filter {
                continue;
            }
            let mut box_r = sn.border_box;
            if let Some(mut tb) = ln.text_bounds {
                tb.x -= item.local_x;
                tb.y -= item.local_y;
                let ux0 = box_r.x.min(tb.x);
                let uy0 = box_r.y.min(tb.y);
                let ux1 = box_r.right().max(tb.right());
                let uy1 = box_r.bottom().max(tb.bottom());
                box_r = Rect {
                    x: ux0,
                    y: uy0,
                    width: (ux1 - ux0).max(0.0),
                    height: (uy1 - uy0).max(0.0),
                };
            }
            if let Some(mr) = ln.list_marker_rect() {
                let ux0 = box_r.x.min(mr.x);
                let uy0 = box_r.y.min(mr.y);
                let ux1 = box_r.right().max(mr.right());
                let uy1 = box_r.bottom().max(mr.bottom());
                box_r = Rect {
                    x: ux0,
                    y: uy0,
                    width: (ux1 - ux0).max(0.0),
                    height: (uy1 - uy0).max(0.0),
                };
            }
            box_r.x -= item.x_scroll;
            box_r.y -= item.y_scroll;
            let r = crate::stacking::mapped(box_r, item.world);
            if r.width <= 0.0 || r.height <= 0.0 {
                continue;
            }
            let (mut ink_ml, mut ink_mr, mut ink_mt, mut ink_mb) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
            for sh in &ln.style.box_shadows {
                if !sh.inset {
                    let p = sh.blur.max(0.5) * 1.6 + sh.spread.max(0.0) + 2.0;
                    ink_ml = ink_ml.max(p - sh.offset_x);
                    ink_mr = ink_mr.max(p + sh.offset_x);
                    ink_mt = ink_mt.max(p - sh.offset_y);
                    ink_mb = ink_mb.max(p + sh.offset_y);
                }
            }
            if ln.style.outline_visible && ln.style.outline_width > 0.0 {
                let ow = ln.style.outline_width + ln.style.outline_offset.max(0.0) + 2.0;
                ink_ml = ink_ml.max(ow);
                ink_mr = ink_mr.max(ow);
                ink_mt = ink_mt.max(ow);
                ink_mb = ink_mb.max(ow);
            }
            if !ln.text_runs.is_empty()
                && let Some((dx, dy, _)) = ln.style.text_shadow
            {
                let p = 4.0;
                ink_ml = ink_ml.max(p - dx);
                ink_mr = ink_mr.max(p + dx);
                ink_mt = ink_mt.max(p - dy);
                ink_mb = ink_mb.max(p + dy);
            }
            // CSS filter blur/drop-shadow halos bleed outside the element's box; expand
            // the dirty rect by the filter kernel extent so a clipped scroll-blit repaint
            // reproduces the full-paint halo exactly.
            if let Some(filters) = &ln.style.filters {
                use ferrum_css::effects::Effect;
                let halo: f32 = filters
                    .iter()
                    .map(|f| match *f {
                        Effect::Shadow { x, y, sigma, .. } => {
                            x.abs().max(y.abs()) + 3.0 * sigma + 2.0
                        }
                        Effect::Blur(sigma) => 3.0 * sigma + 2.0,
                        _ => 0.0,
                    })
                    .sum();
                if halo > 0.0 {
                    ink_ml += halo;
                    ink_mr += halo;
                    ink_mt += halo;
                    ink_mb += halo;
                }
            }
            // Stationary `position: fixed` nodes whose true visual ink bounds lie
            // completely outside the trimmed `scroll_subrect` are never shifted by
            // `scroll_rect_y` and must not inflate `overlay_rects` across the sub-rect!
            if let Some(sr) = trimmed_subrect
                && item.fixed
                && !sticky
                && !sn.has_transform
            {
                let ix0 = (r.x - ink_ml).max(item.clip.x).max(0.0);
                let iy0 = (r.y - ink_mt).max(item.clip.y).max(0.0);
                let ix1 = (r.x + r.width + ink_mr)
                    .min(item.clip.right())
                    .min(self.viewport_width);
                let iy1 = (r.y + r.height + ink_mb)
                    .min(item.clip.bottom())
                    .min(self.viewport_height);
                if ix1 <= sr.x + 1e-3
                    || ix0 >= sr.right() - 1e-3
                    || iy1 <= sr.y + 1e-3
                    || iy0 >= sr.bottom() - 1e-3
                {
                    continue;
                }
            }
            let (ml, mr, mt, mb) = (
                ink_ml.max(4.0),
                ink_mr.max(4.0),
                ink_mt.max(4.0),
                ink_mb.max(4.0),
            );
            let x0 = (r.x - ml).max(item.clip.x).max(0.0);
            let y0 = (r.y - mt).max(item.clip.y).max(0.0);
            let x1 = (r.x + r.width + mr)
                .min(item.clip.right())
                .min(self.viewport_width);
            let y1 = (r.y + r.height + mb)
                .min(item.clip.bottom())
                .min(self.viewport_height);
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            let cand = Rect {
                x: x0,
                y: y0,
                width: x1 - x0,
                height: y1 - y0,
            };
            // Merge overlapping/adjacent rects inside the same fixed/sticky container
            // so a navbar with 50 links collapses into one tight dirty rect, WITHOUT
            // collapsing L-shaped bars (top navbar + left sidebar) into a full-screen bbox.
            let mut merged = false;
            let cand_area = (cand.width.max(0.0) as f64) * (cand.height.max(0.0) as f64);
            for existing in &mut rects {
                let overlaps = cand.x <= existing.right() + 2.0
                    && cand.right() >= existing.x - 2.0
                    && cand.y <= existing.bottom() + 2.0
                    && cand.bottom() >= existing.y - 2.0;
                if overlaps {
                    let nx0 = existing.x.min(cand.x);
                    let ny0 = existing.y.min(cand.y);
                    let nx1 = existing.right().max(cand.right());
                    let ny1 = existing.bottom().max(cand.bottom());
                    let existing_area =
                        (existing.width.max(0.0) as f64) * (existing.height.max(0.0) as f64);
                    let union_area = ((nx1 - nx0).max(0.0) as f64) * ((ny1 - ny0).max(0.0) as f64);
                    if union_area <= existing_area + cand_area + DIRTY_RECT_MERGE_AREA_SLACK {
                        *existing = Rect {
                            x: nx0,
                            y: ny0,
                            width: nx1 - nx0,
                            height: ny1 - ny0,
                        };
                        merged = true;
                        break;
                    }
                }
            }
            if !merged {
                rects.push(cand);
            }
        }
        Some(rects)
    }

    /// Computes both the fixed/sticky overlay dirty rects AND a trimmed inner
    /// `scroll_subrect` that excludes stationary opaque edge-pinned `position: fixed`
    /// bars (top navbar, bottom bar, left/right sidebars) whenever no scrolling or
    /// sticky layer paints above them in stacking order.
    pub fn scroll_blit_fixed_plan(
        &self,
        scroll_x: f32,
        scroll_y: f32,
        elem_scroll_y: Option<&dyn ElementScroll>,
    ) -> Option<ScrollBlitFixedPlan> {
        let placed = self.placements(scroll_x, scroll_y, elem_scroll_y);
        // A `backdrop-filter` samples the pixels painted behind it; blitting
        // shifted rows would leave a frozen backdrop under the filter, so fall
        // back to a clipped full repaint.
        for idx in 0..self.static_nodes.len() {
            if placed.node(idx).style.has_backdrop_filter {
                return None;
            }
        }
        let full = Rect {
            x: 0.0,
            y: 0.0,
            width: self.viewport_width,
            height: self.viewport_height,
        };
        if self.viewport_width < 64.0 || self.viewport_height < 64.0 {
            let overlay_rects = self.collect_fixed_and_sticky_rects(&placed, None)?;
            return Some(ScrollBlitFixedPlan {
                scroll_subrect: full,
                overlay_rects,
            });
        }
        let n = self.static_nodes.len();
        let mut in_sticky = vec![false; n];
        for (idx, sn) in self.static_nodes.iter().enumerate() {
            let parent_sticky = sn.parent.is_some_and(|p| in_sticky[p]);
            let ln = placed.node(idx);
            let is_active_sticky = sn.position == Position::Sticky
                && (ln.style.top != LengthVal::Auto || ln.style.bottom != LengthVal::Auto);
            in_sticky[idx] = parent_sticky || is_active_sticky;
        }
        // Record each node's earliest paint step and the latest paint step of any
        // non-fixed or sticky layer that paints visible pixels. Any opaque fixed bar
        // whose first paint step strictly follows `last_non_fixed_step` is guaranteed
        // to have zero scrolling/sticky content painted over it.
        let mut first_step = vec![usize::MAX; n];
        let mut last_non_fixed_step: Option<usize> = None;
        for (pos, step) in self.plan.iter().enumerate() {
            let idx = step.index;
            if first_step[idx] == usize::MAX {
                first_step[idx] = pos;
            }
            let item = placed.item(idx);
            if (!item.fixed || in_sticky[idx]) && Self::node_paints_itself(placed.node(idx)) {
                last_non_fixed_step = Some(pos);
            }
        }
        let mut bars: Vec<Rect> = Vec::new();
        for (idx, sn) in self.static_nodes.iter().enumerate() {
            if sn.position != Position::Fixed || sn.fixed_cb.is_some() || in_sticky[idx] {
                continue;
            }
            let fstep = first_step[idx];
            if fstep == usize::MAX || last_non_fixed_step.is_some_and(|last| fstep <= last) {
                continue;
            }
            let item = placed.item(idx);
            if !item.fixed
                || item.opacity < 0.999
                || sn.has_filter
                || sn.has_transform
                || sn.has_self_clip
                || sn.has_shape_clip
                || item.clip.width <= 0.0
                || item.clip.height <= 0.0
            {
                continue;
            }
            let ln = placed.node(idx);
            let bg_clip = ln
                .style
                .background_layers
                .last()
                .map_or(ln.style.background_pattern.clip, |l| l.pattern.clip);
            let bg_covers_border = !ln.style.background_clip_text
                && match bg_clip {
                    ferrum_css::BgBox::Border => true,
                    ferrum_css::BgBox::Padding => {
                        let b = ln.dims.border;
                        b.top == 0.0 && b.right == 0.0 && b.bottom == 0.0 && b.left == 0.0
                    }
                    ferrum_css::BgBox::Content => {
                        let b = ln.dims.border;
                        let p = ln.dims.padding;
                        b.top == 0.0
                            && b.right == 0.0
                            && b.bottom == 0.0
                            && b.left == 0.0
                            && p.top == 0.0
                            && p.right == 0.0
                            && p.bottom == 0.0
                            && p.left == 0.0
                    }
                };
            if ln.style.visibility_hidden
                || ln.style.background_color.a < 255
                || !bg_covers_border
                || ln.style.has_border_radius()
                || ln.style.mask_image_url.is_some()
                || ln.style.mask_gradients.is_some()
            {
                continue;
            }
            let mut box_r = sn.border_box;
            box_r.x -= item.x_scroll;
            box_r.y -= item.y_scroll;
            let r = crate::stacking::mapped(box_r, item.world);
            let x0 = r.x.max(item.clip.x).max(0.0);
            let y0 = r.y.max(item.clip.y).max(0.0);
            let x1 = r.right().min(item.clip.right()).min(self.viewport_width);
            let y1 = r.bottom().min(item.clip.bottom()).min(self.viewport_height);
            if x1 - x0 >= 8.0 && y1 - y0 >= 8.0 {
                bars.push(Rect {
                    x: x0,
                    y: y0,
                    width: x1 - x0,
                    height: y1 - y0,
                });
            }
        }
        let (mut sx0, mut sy0, mut sx1, mut sy1) =
            (0.0f32, 0.0f32, self.viewport_width, self.viewport_height);
        for _ in 0..4 {
            let prev = (sx0, sy0, sx1, sy1);
            for &bar in &bars {
                // Full-width top bar
                if bar.x <= sx0 + 0.5
                    && bar.right() >= sx1 - 0.5
                    && bar.y <= sy0 + 0.5
                    && bar.bottom() > sy0 + 1.0
                    && bar.bottom() < sy1 - 1.0
                {
                    sy0 = bar.bottom();
                }
                // Full-width bottom bar
                if bar.x <= sx0 + 0.5
                    && bar.right() >= sx1 - 0.5
                    && bar.bottom() >= sy1 - 0.5
                    && bar.y < sy1 - 1.0
                    && bar.y > sy0 + 1.0
                {
                    sy1 = bar.y;
                }
                // Full-height left sidebar (within remaining vertical band)
                if bar.y <= sy0 + 0.5
                    && bar.bottom() >= sy1 - 0.5
                    && bar.x <= sx0 + 0.5
                    && bar.right() > sx0 + 1.0
                    && bar.right() < sx1 - 1.0
                {
                    sx0 = bar.right();
                }
                // Full-height right sidebar (within remaining vertical band)
                if bar.y <= sy0 + 0.5
                    && bar.bottom() >= sy1 - 0.5
                    && bar.right() >= sx1 - 0.5
                    && bar.x < sx1 - 1.0
                    && bar.x > sx0 + 1.0
                {
                    sx1 = bar.x;
                }
            }
            if (sx0, sy0, sx1, sy1) == prev {
                break;
            }
        }
        let scroll_subrect = if sx1 - sx0 >= 32.0 && sy1 - sy0 >= 32.0 {
            Rect {
                x: sx0,
                y: sy0,
                width: sx1 - sx0,
                height: sy1 - sy0,
            }
        } else {
            full
        };
        let trimmed = (scroll_subrect != full).then_some(scroll_subrect);
        let overlay_rects = self.collect_fixed_and_sticky_rects(&placed, trimmed)?;
        Some(ScrollBlitFixedPlan {
            scroll_subrect,
            overlay_rects,
        })
    }

    /// Returns `true` if `node_id` or any layout ancestor has a CSS `filter`.
    pub fn node_has_filter_in_chain(&self, node_id: NodeId) -> bool {
        let Some(&index) = self.dom_to_index.get(&node_id) else {
            return false;
        };
        let mut cur = Some(index);
        while let Some(i) = cur {
            let Some(sn) = self.static_nodes.get(i) else {
                break;
            };
            if sn.has_filter {
                return true;
            }
            cur = sn.parent;
        }
        false
    }

    /// Returns `true` if `node_id` has outset paint (`box-shadow`, `outline`, `text-shadow`,
    /// or outside list marker) that can extend beyond its own `border_box` even when
    /// `overflow: hidden` is set.
    pub fn node_has_outset_paint(&self, node_id: NodeId) -> bool {
        self.dom_to_index
            .get(&node_id)
            .and_then(|&i| self.static_nodes.get(i))
            .is_some_and(|sn| sn.has_outset_paint)
    }

    /// Returns `true` when `node_id` has an outside list marker or unclipped text
    /// extending beyond its own `border_box`.
    pub fn node_paints_marker_or_overflowing_text(&self, node_id: NodeId) -> bool {
        self.dom_to_index
            .get(&node_id)
            .and_then(|&i| self.static_nodes.get(i))
            .is_some_and(|sn| sn.has_list_marker || (!sn.clips_both_axes && !sn.text_within_border))
    }

    /// Returns `true` when `node_id` either clips ALL of its descendants on both
    /// axes (no unclipped `position: absolute`/`fixed`/top-layer escapee) or is a
    /// leaf box whose own text stays inside `border_box`, guaranteeing that any
    /// paint-only transform/opacity/clip/background change on `node_id` cannot
    /// paint outside `node_viewport_rect(node_id)`.
    pub fn node_is_leaf_or_clipped(&self, node_id: NodeId) -> bool {
        let Some(&index) = self.dom_to_index.get(&node_id) else {
            return false;
        };
        let Some(sn) = self.static_nodes.get(index) else {
            return false;
        };
        // Outset shadows/outlines and CSS filters (e.g. `drop-shadow`) paint outside
        // the element's own border box even when `overflow: hidden` clips descendants.
        if sn.has_outset_paint || sn.has_filter {
            return false;
        }
        if sn.clips_both_axes {
            let mut cur = index + 1;
            while let Some(child) = self.static_nodes.get(cur) {
                if child.parent.is_none_or(|p| p < index) {
                    break;
                }
                if child.is_top_layer
                    || child.node_is_fixed
                    || child.clip_parent.is_none_or(|cp| cp < index)
                {
                    return false;
                }
                cur += 1;
            }
            return true;
        }
        if !sn.text_within_border {
            return false;
        }
        if !sn.has_children {
            return true;
        }
        // An unclipped non-leaf node can still use localized damage if every
        // descendant in its subtree paints strictly within `sn.border_box`.
        let bb = sn.border_box;
        let mut cur = index + 1;
        while let Some(child) = self.static_nodes.get(cur) {
            if child.parent.is_none_or(|p| p < index) {
                break;
            }
            if child.is_top_layer
                || child.node_is_fixed
                || child.position == ferrum_css::Position::Sticky
                || child.has_transform
                || child.has_filter
                || child.has_outset_paint
                || !child.text_within_border
                || child.scroll_limits != (0.0, 0.0)
            {
                return false;
            }
            let cb = child.border_box;
            if cb.x < bb.x - 1.0
                || cb.y < bb.y - 1.0
                || cb.right() > bb.right() + 1.0
                || cb.bottom() > bb.bottom() + 1.0
            {
                return false;
            }
            cur += 1;
        }
        true
    }

    /// Returns `true` when `node_id` clips its overflow on both axes and every
    /// descendant box stays clipped inside `node_id`'s subtree, so any animated
    /// `::before`/`::after` pseudo-element cannot paint outside `node_viewport_rect(node_id)`.
    pub fn node_clips_pseudo_children(&self, node_id: NodeId) -> bool {
        let Some(&index) = self.dom_to_index.get(&node_id) else {
            return false;
        };
        let Some(sn) = self.static_nodes.get(index) else {
            return false;
        };
        if !sn.clips_both_axes {
            return false;
        }
        let mut cur = index + 1;
        while let Some(child) = self.static_nodes.get(cur) {
            if child.parent.is_none_or(|p| p < index) {
                break;
            }
            if child.is_top_layer
                || child.node_is_fixed
                || child.clip_parent.is_none_or(|cp| cp < index)
            {
                return false;
            }
            cur += 1;
        }
        true
    }

    /// Checks whether inner `overflow: auto/scroll` container `node_id` can safely
    /// shift its interior pixels with `Painter::scroll_rect_y` during a pure
    /// vertical inner scroll. Returns `None` when the container has a gradient/image
    /// background (fixed to the padding box), transforms, filters, or non-trivial clips.
    pub fn inner_scroll_blit_spec(
        &self,
        node_id: NodeId,
        scroll_x: f32,
        scroll_y: f32,
        elem_scroll_y: Option<&dyn ElementScroll>,
    ) -> Option<InnerScrollBlitSpec> {
        let &index = self.dom_to_index.get(&node_id)?;
        let sn = self.static_nodes.get(index)?;
        if !sn.has_overflow_hidden
            || sn.has_transform
            || sn.has_filter
            || sn.has_self_clip
            || sn.has_shape_clip
        {
            return None;
        }
        let placed = self.placements(scroll_x, scroll_y, elem_scroll_y);
        // Reject any ancestor filter, shape/curved clip, mask, blend mode, or
        // backdrop-filter because blitting framebuffer pixels shifts already-filtered
        // or masked stationary scrollport edges instead of matching a full repaint.
        let mut anc = sn.parent;
        while let Some(p) = anc {
            let psn = &self.static_nodes[p];
            if psn.has_filter || psn.has_shape_clip || psn.has_curved_overflow {
                return None;
            }
            let pst = &placed.node(p).style;
            if pst.mask_image_url.is_some()
                || pst.mask_gradients.is_some()
                || pst.mix_blend_mode_non_normal
                || pst.has_backdrop_filter
            {
                return None;
            }
            anc = psn.parent;
        }
        // `backdrop-filter` descendants would shift their filtered pixels
        // with the scrollport; force a clipped repaint instead.
        let mut cur = index + 1;
        while let Some(csn) = self.static_nodes.get(cur) {
            if csn.parent.is_none_or(|p| p < index) {
                break;
            }
            if placed.node(cur).style.has_backdrop_filter {
                return None;
            }
            cur += 1;
        }
        let item = placed.item(index);
        if item.opacity < 0.999
            || item.curved_parent.is_some()
            || item.clip.width <= 0.0
            || item.clip.height <= 0.0
        {
            return None;
        }
        // Require pure axis-aligned translation (no rotation/scale/skew).
        let w = item.world;
        if (w.a - 1.0).abs() > 1e-4
            || w.b.abs() > 1e-4
            || w.c.abs() > 1e-4
            || (w.d - 1.0).abs() > 1e-4
        {
            return None;
        }
        let ln = placed.node(index);
        let st = &ln.style;
        // Require a solid opaque background on the scroll container itself (and no
        // stationary inset box-shadow) so shifting its interior never smears a
        // transparent page background, gradient, or inset shadow.
        let bg_clip = st
            .background_layers
            .last()
            .map_or(st.background_pattern.clip, |l| l.pattern.clip);
        let bg_covers_padding = !st.background_clip_text
            && match bg_clip {
                ferrum_css::BgBox::Border | ferrum_css::BgBox::Padding => true,
                ferrum_css::BgBox::Content => {
                    let p = ln.dims.padding;
                    p.top == 0.0 && p.right == 0.0 && p.bottom == 0.0 && p.left == 0.0
                }
            };
        if st.background_color.a < 255
            || !bg_covers_padding
            || st.background_gradient.is_some()
            || st.background_image_url.is_some()
            || st
                .background_layers
                .iter()
                .any(|l| !matches!(l.image, ferrum_css::BackgroundLayerImage::None))
            || st.mask_image_url.is_some()
            || st.mask_gradients.is_some()
            || st.mix_blend_mode_non_normal
            || st.has_backdrop_filter
            || st.box_shadows.iter().any(|sh| sh.inset)
        {
            return None;
        }
        let mut r = sn.padding_box;
        r.x -= item.x_scroll;
        r.y -= item.y_scroll;
        let r = crate::stacking::mapped(r, w);
        let x0 = r.x.max(item.clip.x).max(0.0);
        let y0 = r.y.max(item.clip.y).max(0.0);
        let x1 = r.right().min(item.clip.right()).min(self.viewport_width);
        let y1 = r.bottom().min(item.clip.bottom()).min(self.viewport_height);
        if x1 - x0 < 16.0 || y1 - y0 < 16.0 {
            return None;
        }
        let port_rect = Rect {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        };
        // Verify no non-fixed, non-sticky layer that does NOT scroll with this
        // container (including higher-z siblings AND stationary `position: absolute`
        // descendants whose containing block lies outside this scroller) paints above
        // this scrollport and overlaps its interior (fixed/sticky overlays are handled
        // separately via `fixed_sticky_rects`).
        let mut seen_self = false;
        let scrolls_with_index = |mut cand: usize| -> bool {
            while cand != index {
                let csn = &self.static_nodes[cand];
                if csn.is_top_layer || csn.node_is_fixed {
                    return false;
                }
                let next = match csn.position {
                    Position::Fixed => csn.fixed_cb,
                    Position::Absolute => csn.abs_cb,
                    _ => csn.parent,
                };
                match next {
                    Some(p) if p == index => return true,
                    Some(p) if p < index => return false,
                    Some(p) => cand = p,
                    None => return false,
                }
            }
            false
        };
        for step in &self.plan {
            let si = step.index;
            if si == index {
                seen_self = true;
                continue;
            }
            if !seen_self {
                continue;
            }
            let sit = placed.item(si);
            let ssn = &self.static_nodes[si];
            if sit.fixed || ssn.position == Position::Sticky || scrolls_with_index(si) {
                continue;
            }
            let sln = placed.node(si);
            if !Self::node_paints_itself(sln) {
                continue;
            }
            // A CSS filter on a higher-stacking sibling (or its ancestor) can blur or
            // cast a drop-shadow arbitrarily far into the scrollport.
            let mut fcur = Some(si);
            while let Some(fi) = fcur {
                let fsn = &self.static_nodes[fi];
                if fsn.has_filter {
                    return None;
                }
                fcur = fsn.parent;
            }
            let mut sb = ssn.border_box;
            if let Some(tb) = sln.text_bounds {
                let x0 = sb.x.min(tb.x);
                let y0 = sb.y.min(tb.y);
                let x1 = sb.right().max(tb.right());
                let y1 = sb.bottom().max(tb.bottom());
                sb = Rect {
                    x: x0,
                    y: y0,
                    width: x1 - x0,
                    height: y1 - y0,
                };
            }
            if let Some(mr) = sln.list_marker_rect() {
                let x0 = sb.x.min(mr.x);
                let y0 = sb.y.min(mr.y);
                let x1 = sb.right().max(mr.right());
                let y1 = sb.bottom().max(mr.bottom());
                sb = Rect {
                    x: x0,
                    y: y0,
                    width: (x1 - x0).max(0.0),
                    height: (y1 - y0).max(0.0),
                };
            }
            let (mut ml, mut mr, mut mt, mut mb) = (4.0f32, 4.0f32, 4.0f32, 4.0f32);
            for sh_spec in &sln.style.box_shadows {
                if !sh_spec.inset {
                    let p = sh_spec.blur.max(0.5) * 1.6 + sh_spec.spread.max(0.0) + 2.0;
                    ml = ml.max(p - sh_spec.offset_x);
                    mr = mr.max(p + sh_spec.offset_x);
                    mt = mt.max(p - sh_spec.offset_y);
                    mb = mb.max(p + sh_spec.offset_y);
                }
            }
            if sln.style.outline_visible && sln.style.outline_width > 0.0 {
                let o = sln.style.outline_width + sln.style.outline_offset.max(0.0) + 2.0;
                ml = ml.max(o);
                mr = mr.max(o);
                mt = mt.max(o);
                mb = mb.max(o);
            }
            if let Some((ox, oy, _)) = sln.style.text_shadow {
                let p = 4.0f32;
                ml = ml.max(p - ox);
                mr = mr.max(p + ox);
                mt = mt.max(p - oy);
                mb = mb.max(p + oy);
            }
            sb.x -= ml;
            sb.y -= mt;
            sb.width += ml + mr;
            sb.height += mt + mb;
            sb.x -= sit.x_scroll;
            sb.y -= sit.y_scroll;
            let sr = crate::stacking::mapped(sb, sit.world);
            let sx0 = sr.x.max(sit.clip.x);
            let sy0 = sr.y.max(sit.clip.y);
            let sx1 = sr.right().min(sit.clip.right());
            let sy1 = sr.bottom().min(sit.clip.bottom());
            if sx1 > sx0
                && sy1 > sy0
                && sx0 < port_rect.right() + 2.0
                && sx1 > port_rect.x - 2.0
                && sy0 < port_rect.bottom() + 2.0
                && sy1 > port_rect.y - 2.0
            {
                return None;
            }
        }
        let radii = if st.has_border_radius() {
            st.resolved_border_radius(sn.border_box.width, sn.border_box.height)
        } else {
            [0.0; 4]
        };
        let (has_horizontal_scrollbar, has_vertical_scrollbar) = ln.overlay_scrollbars(sn.scroll_limits);
        Some(InnerScrollBlitSpec {
            port_rect,
            unclipped_right: r.right(),
            unclipped_bottom: r.bottom(),
            top_radius: radii[0].max(radii[1]),
            bottom_radius: radii[2].max(radii[3]),
            has_vertical_scrollbar,
            has_horizontal_scrollbar,
        })
    }

    /// Computes exact `(dst_rect, clip_rect)` in `vp_rect`-local device pixels for a
    /// candidate GPU NV12 `<video>` overlay element, matching `replaced::fit`.
    /// Allows `border-radius` and `curved_parent` (masked via transparent corner punch);
    /// returns `None` if absent, hidden, offscreen, transformed, filtered, or translucent.
    #[allow(clippy::too_many_arguments)]
    pub fn video_overlay_geometry(
        &self,
        node_id: NodeId,
        intrinsic: (u32, u32),
        vp_rect: Rect,
        scroll_x: f32,
        scroll_y: f32,
        zoom: f32,
        elem_scroll_y: Option<&dyn ElementScroll>,
    ) -> Option<(Rect, Rect)> {
        if intrinsic.0 == 0 || intrinsic.1 == 0 {
            return None;
        }
        let &index = self.dom_to_index.get(&node_id)?;
        let mut cur = Some(index);
        while let Some(i) = cur {
            let sn = self.static_nodes.get(i)?;
            if sn.has_filter || sn.has_transform {
                return None;
            }
            cur = sn.parent;
        }
        let z = zoom.max(0.1);
        let placed = self.placements(scroll_x / z, scroll_y / z, elem_scroll_y);
        let item = placed.item(index);
        if item.opacity < 0.999
            || item.world != ferrum_css::matrix::Affine::IDENTITY
            || item.clip.width <= 0.0
            || item.clip.height <= 0.0
        {
            return None;
        }
        let ln = placed.node(index);
        if ln.style.visibility_hidden {
            return None;
        }
        let cb = self.static_nodes[index].content_box;
        let cx = vp_rect.x + (cb.x - item.x_scroll) * z;
        let cy = if item.fixed {
            vp_rect.y + (cb.y - item.extra_y) * z
        } else {
            vp_rect.y + (cb.y - item.extra_y) * z - scroll_y
        };
        let cw = cb.width * z;
        let ch = cb.height * z;
        if cw < 1.0 || ch < 1.0 {
            return None;
        }
        let content = Rect {
            x: cx,
            y: cy,
            width: cw,
            height: ch,
        };
        let dst = crate::replaced::fit(&ln.style, content, intrinsic, z, 1.0);
        if dst.width < 1.0 || dst.height < 1.0 {
            return None;
        }
        let anc_x0 = (vp_rect.x + item.clip.x * z).floor();
        let anc_y0 = (vp_rect.y + item.clip.y * z).floor();
        let anc_x1 = (vp_rect.x + item.clip.right() * z).ceil();
        let anc_y1 = (vp_rect.y + item.clip.bottom() * z).ceil();
        let clip_x0 = anc_x0.max(cx.floor()).max(vp_rect.x);
        let clip_y0 = anc_y0.max(cy.floor()).max(vp_rect.y);
        let clip_x1 = anc_x1.min((cx + cw).ceil()).min(vp_rect.right());
        let clip_y1 = anc_y1.min((cy + ch).ceil()).min(vp_rect.bottom());
        if clip_x1 <= clip_x0 || clip_y1 <= clip_y0 {
            return None;
        }
        let vis_x0 = dst.x.max(clip_x0);
        let vis_y0 = dst.y.max(clip_y0);
        let vis_x1 = dst.right().min(clip_x1);
        let vis_y1 = dst.bottom().min(clip_y1);
        if vis_x1 <= vis_x0 || vis_y1 <= vis_y0 {
            return None;
        }
        let dst_local = Rect {
            x: dst.x - vp_rect.x,
            y: dst.y - vp_rect.y,
            width: dst.width,
            height: dst.height,
        };
        let clip_local = Rect {
            x: clip_x0 - vp_rect.x,
            y: clip_y0 - vp_rect.y,
            width: clip_x1 - clip_x0,
            height: clip_y1 - clip_y0,
        };
        Some((dst_local, clip_local))
    }

    /// Apply a sample of paint-only properties without rebuilding line boxes.
    /// Hit testing, sticky positioning and the paint pass share this tree.
    /// Returns `true` if any box bounds changed (e.g. via `transform`).
    pub fn update_layers(&mut self, layers: &HashMap<NodeId, ComputedStyle>) -> bool {
        // The traversal writes into the node tree, which would invalidate the
        // shared-reference provenance of the cached placement node pointers.
        self.invalidate_placement_nodes();
        if layers.is_empty() {
            return false;
        }
        fn apply_paint_style(
            node: &mut LayoutNode,
            style: &ComputedStyle,
            is_pseudo: bool,
            in_scroller: bool,
            dom_bounds_changed: &mut bool,
            pseudo_bounds_changed: &mut bool,
            y_changed: &mut bool,
            stacking_changed: &mut bool,
        ) {
            let bb = node.dims.border_box();
            let old = node.style.transforms.resolve(bb.width, bb.height);
            let new = style.transforms.resolve(bb.width, bb.height);
            let dx = new.e - old.e;
            let dy = new.f - old.f;
            if dx != 0.0 || dy != 0.0 {
                node.translate_subtree(dx, dy);
                if dy != 0.0 || in_scroller {
                    *y_changed = true;
                }
                if is_pseudo {
                    *pseudo_bounds_changed = true;
                } else {
                    *dom_bounds_changed = true;
                }
            }
            if node.style.transforms != style.transforms {
                if node.style.transforms.active() != style.transforms.active() {
                    *stacking_changed = true;
                }
                if is_pseudo {
                    *pseudo_bounds_changed = true;
                } else {
                    *dom_bounds_changed = true;
                }
            }
            if node.style.opacity != style.opacity
                || node.style.filters != style.filters
                || node.style.backdrop_filters != style.backdrop_filters
                || node.style.has_backdrop_filter != style.has_backdrop_filter
                || node.style.scrollbar_width != style.scrollbar_width
                || node.style.scrollbar_color != style.scrollbar_color
                || node.style.scrollbar_gutter != style.scrollbar_gutter
                || node.style.webkit_scrollbar != style.webkit_scrollbar
                || node.style.color_scheme != style.color_scheme
                || node.style.box_shadows != style.box_shadows
                || node.style.has_clip_path != style.has_clip_path
                || node.style.clip_inset != style.clip_inset
                || node.style.clip_path != style.clip_path
                || node.style.border_radius != style.border_radius
                || node.style.border_radius_len != style.border_radius_len
            {
                *stacking_changed = true;
            }
            node.style.transforms = style.transforms.clone();
            node.style.opacity = style.opacity;
            node.style.color = style.color;
            node.style.background_color = style.background_color;
            node.style.background_pos_x = style.background_pos_x;
            node.style.background_pos_y = style.background_pos_y;
            node.style.background_layers = style.background_layers.clone();
            node.style.border_top_color = style.border_top_color;
            node.style.border_right_color = style.border_right_color;
            node.style.border_bottom_color = style.border_bottom_color;
            node.style.border_left_color = style.border_left_color;
            node.style.border_current_color = style.border_current_color;
            node.style.border_radius = style.border_radius;
            node.style.border_radius_len = style.border_radius_len.clone();
            node.style.box_shadows = style.box_shadows.clone();
            node.style.filters = style.filters.clone();
            node.style.backdrop_filters = style.backdrop_filters.clone();
            node.style.has_backdrop_filter = style.has_backdrop_filter;
            node.style.scrollbar_width = style.scrollbar_width;
            node.style.scrollbar_color = style.scrollbar_color;
            node.style.scrollbar_gutter = style.scrollbar_gutter;
            node.style.webkit_scrollbar = style.webkit_scrollbar;
            node.style.color_scheme = style.color_scheme;
            node.style.has_clip_path = style.has_clip_path;
            node.style.clip_inset = style.clip_inset.clone();
            node.style.clip_path = style.clip_path.clone();
            if is_pseudo {
                for run in &mut node.text_runs {
                    run.style.color = style.color;
                    run.style.opacity = style.opacity;
                    run.style.background_color = style.background_color;
                }
            }
        }
        fn visit(
            node: &mut LayoutNode,
            layers: &HashMap<NodeId, ComputedStyle>,
            in_scroller: bool,
            dom_bounds_changed: &mut bool,
            pseudo_bounds_changed: &mut bool,
            y_changed: &mut bool,
            stacking_changed: &mut bool,
        ) {
            if let Some(style) = node.dom_node.and_then(|id| layers.get(&id)) {
                apply_paint_style(
                    node,
                    style,
                    false,
                    in_scroller,
                    dom_bounds_changed,
                    pseudo_bounds_changed,
                    y_changed,
                    stacking_changed,
                );
                if style.before_block.is_some() {
                    node.style.before_block = style.before_block.clone();
                }
                if style.after_block.is_some() {
                    node.style.after_block = style.after_block.clone();
                }
            } else if let Some(pseudo) = node.pseudo_origin {
                let target = match pseudo {
                    PseudoOrigin::Before(owner) => {
                        layers.get(&owner).and_then(|s| s.before_block.as_deref())
                    }
                    PseudoOrigin::After(owner) => {
                        layers.get(&owner).and_then(|s| s.after_block.as_deref())
                    }
                };
                if let Some(style) = target {
                    apply_paint_style(
                        node,
                        style,
                        true,
                        in_scroller,
                        dom_bounds_changed,
                        pseudo_bounds_changed,
                        y_changed,
                        stacking_changed,
                    );
                }
            }
            if node.pseudo_origin.is_none() {
                for run in &mut node.text_runs {
                    if let Some(style) = layers.get(&run.style_node) {
                        run.style.opacity = style.opacity;
                        run.style.background_color = style.background_color;
                        if run.inline_bg.is_some() {
                            run.inline_bg = Some(style.background_color.to_rgba_array());
                        }
                    }
                }
            }
            let is_scroller = node.style.overflow_y_scrollable
                || matches!(
                    node.style.overflow_x,
                    ferrum_css::style::Overflow::Auto | ferrum_css::style::Overflow::Scroll
                );
            let is_non_scrolling_clip = node.style.overflow_hidden
                && !is_scroller
                && node.style.overflow_x != ferrum_css::style::Overflow::Visible
                && node.style.overflow_y != ferrum_css::style::Overflow::Visible;
            let child_scroller = if is_scroller {
                true
            } else if is_non_scrolling_clip {
                false
            } else {
                in_scroller
            };
            for c in &mut node.children {
                visit(
                    c,
                    layers,
                    child_scroller,
                    dom_bounds_changed,
                    pseudo_bounds_changed,
                    y_changed,
                    stacking_changed,
                );
            }
        }
        fn sync_static_boxes(
            node: &LayoutNode,
            static_nodes: &mut [crate::stacking::StaticNode],
            cursor: &mut usize,
        ) {
            if let Some(sn) = static_nodes.get_mut(*cursor) {
                sn.border_box = node.dims.border_box();
                sn.padding_box = node.dims.padding_box();
                sn.content_box = node.dims.content;
            }
            *cursor += 1;
            for c in &node.children {
                sync_static_boxes(c, static_nodes, cursor);
            }
        }
        let mut dom_bounds_changed = false;
        let mut pseudo_bounds_changed = false;
        let mut y_changed = false;
        let mut stacking_changed = false;
        visit(
            &mut self.root,
            layers,
            false,
            &mut dom_bounds_changed,
            &mut pseudo_bounds_changed,
            &mut y_changed,
            &mut stacking_changed,
        );
        if dom_bounds_changed || pseudo_bounds_changed || stacking_changed {
            if dom_bounds_changed || y_changed || stacking_changed {
                // Transforms or opacity/filter/clip-path changes can move DOM boxes
                // or change content height / stacking contexts.
                self.node_bounds.clear();
                self.content_height = self.viewport_height;
                record_bounds(
                    &mut self.root,
                    &mut self.node_bounds,
                    &mut self.content_height,
                    false,
                    None,
                );
            }
            if !stacking_changed && !y_changed {
                // Pure horizontal transform update outside scroll containers:
                // stacking order, cull Y-ranges, scroll limits, and `dom_to_index`
                // are invariant — refresh `static_nodes` boxes in place (~0.02 ms).
                let mut cursor = 0usize;
                sync_static_boxes(&self.root, &mut self.static_nodes, &mut cursor);
                if cursor != self.static_nodes.len() {
                    let prepared = crate::stacking::prepare(&self.root, &self.modal_dialogs);
                    self.plan = prepared.steps;
                    self.static_nodes = prepared.static_nodes;
                    self.dom_to_index = prepared.dom_to_index;
                    self.invalidate_placements();
                }
            } else {
                let prepared = crate::stacking::prepare(&self.root, &self.modal_dialogs);
                self.plan = prepared.steps;
                self.static_nodes = prepared.static_nodes;
                self.dom_to_index = prepared.dom_to_index;
            }
            self.invalidate_placements();
        }
        dom_bounds_changed
    }
}

fn record_bounds(
    ln: &mut LayoutNode,
    map: &mut HashMap<NodeId, Rect>,
    max_y: &mut f32,
    in_fixed: bool,
    clip_bottom: Option<f32>,
) {
    let bb = ln.dims.border_box();
    let fixed = in_fixed || ln.is_fixed;
    if !fixed {
        let contrib = bb.y + bb.height + ln.dims.margin.bottom;
        let effective = match clip_bottom {
            Some(cb) if !is_out_of_flow(&ln.style) => contrib.min(cb),
            _ => contrib,
        };
        *max_y = max_y.max(effective);
    }
    if let Some(id) = ln.dom_node {
        map.entry(id).or_insert(bb);
    }
    // Inline descendants without their own LayoutNode carry their fragment
    // rectangles relative to this block's content origin.
    let content = ln.dims.content;
    for &(id, rel) in &ln.inline_boxes {
        let rect = Rect {
            x: content.x + rel.x,
            y: content.y + rel.y,
            width: rel.width,
            height: rel.height,
        };
        match map.entry(id) {
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(rect);
            }
            std::collections::hash_map::Entry::Occupied(mut e) => {
                let old = *e.get();
                let x0 = old.x.min(rect.x);
                let y0 = old.y.min(rect.y);
                let x1 = old.right().max(rect.right());
                let y1 = old.bottom().max(rect.bottom());
                e.insert(Rect {
                    x: x0,
                    y: y0,
                    width: (x1 - x0).max(0.0),
                    height: (y1 - y0).max(0.0),
                });
            }
        }
    }
    if ln.text_runs.is_empty() {
        ln.text_bounds = None;
    } else {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_rx = f32::NEG_INFINITY;
        let mut max_ry = f32::NEG_INFINITY;
        for r in &ln.text_runs {
            if !fixed {
                let contrib = r.rect.y + r.rect.height;
                let effective = match clip_bottom {
                    Some(cb) if !is_out_of_flow(&ln.style) => contrib.min(cb),
                    _ => contrib,
                };
                *max_y = max_y.max(effective);
            }
            map.entry(r.style_node).or_insert(r.rect);
            min_x = min_x.min(r.rect.x);
            min_y = min_y.min(r.rect.y);
            max_rx = max_rx.max(r.rect.x + r.rect.width);
            max_ry = max_ry.max(r.rect.y + r.rect.height);
        }
        ln.text_bounds = Some(Rect {
            x: min_x,
            y: min_y,
            width: (max_rx - min_x).max(0.0),
            height: (max_ry - min_y).max(0.0),
        });
    }
    let child_clip = if ln.style.overflow_hidden && ln.style.overflow_y != ferrum_css::style::Overflow::Visible {
        let pb = ln.dims.padding_box().bottom();
        Some(clip_bottom.map_or(pb, |c| c.min(pb)))
    } else {
        clip_bottom
    };
    for c in &mut ln.children {
        record_bounds(c, map, max_y, fixed, child_clip);
    }
}

fn resolve_edges(style: &ComputedStyle, containing_w: f32) -> (EdgeSizes, EdgeSizes, EdgeSizes) {
    let pad = EdgeSizes {
        top: style.padding_top.resolve_or(containing_w, 0.0).max(0.0),
        right: style.padding_right.resolve_or(containing_w, 0.0).max(0.0),
        bottom: style.padding_bottom.resolve_or(containing_w, 0.0).max(0.0),
        left: style.padding_left.resolve_or(containing_w, 0.0).max(0.0),
    };
    let bdr = EdgeSizes {
        top: style.border_top_width.max(0.0),
        right: style.border_right_width.max(0.0),
        bottom: style.border_bottom_width.max(0.0),
        left: style.border_left_width.max(0.0),
    };
    let mar = EdgeSizes {
        top: style.margin_top.resolve_or(containing_w, 0.0),
        right: style.margin_right.resolve_or(containing_w, 0.0),
        bottom: style.margin_bottom.resolve_or(containing_w, 0.0),
        left: style.margin_left.resolve_or(containing_w, 0.0),
    };
    (pad, bdr, mar)
}

// Transfer a definite, constrained cross size through the preferred ratio.
// This is a used size, not an intrinsic contribution. In particular a
// percentage height must not contaminate the intrinsic width cache.
fn transferred_width(style:&ComputedStyle, containing_h:f32, pad:&EdgeSizes, bdr:&EdgeSizes)->Option<f32> {
    let ratio=style.aspect_ratio?;
    resolve_height_len(&style.height, containing_h)?;
    let h=apply_explicit_height_constraints(style,containing_h,pad,bdr,0.);
    let height=if style.box_sizing==BoxSizing::BorderBox {h+pad.vertical()+bdr.vertical()} else {h};
    let width=ratio*height;
    width.is_finite().then_some(width)
}

#[derive(Clone, Copy, Default)]
struct IntrinsicWidths {
    width: Option<f32>,
    min: Option<f32>,
    max: Option<f32>,
}

fn resolve_box_width(
    style: &ComputedStyle,
    containing_w: f32,
    containing_h: f32,
    pad: &EdgeSizes,
    bdr: &EdgeSizes,
    mar: &mut EdgeSizes,
    shrink_to_fit: Option<f32>,
    intrinsic: IntrinsicWidths,
    allow_auto_margins: bool,
) -> f32 {
    resolve_box_width_in_slot(
        style,
        containing_w,
        containing_w,
        containing_h,
        pad,
        bdr,
        mar,
        shrink_to_fit,
        intrinsic,
        allow_auto_margins,
    )
}

#[allow(clippy::too_many_arguments)]
fn resolve_box_width_in_slot(
    style: &ComputedStyle,
    containing_w: f32,
    available_w: f32,
    containing_h: f32,
    pad: &EdgeSizes,
    bdr: &EdgeSizes,
    mar: &mut EdgeSizes,
    shrink_to_fit: Option<f32>,
    intrinsic: IntrinsicWidths,
    allow_auto_margins: bool,
) -> f32 {
    let horiz_pb = pad.horizontal() + bdr.horizontal();
    let preferred = style.width.resolve(containing_w).or_else(|| {
        if style.width.is_auto() && !style.width_intrinsic.is_intrinsic() {
            transferred_width(style,containing_h,pad,bdr)
        } else {
            None
        }
    });
    let mut content_w = if let Some(explicit) = preferred {
        if style.box_sizing == BoxSizing::BorderBox {
            (explicit - horiz_pb).max(0.0)
        } else {
            explicit.max(0.0)
        }
    } else if let Some(intr_w) = intrinsic.width {
        intr_w.max(0.0)
    } else if let Some(fit_w) = shrink_to_fit {
        let raw_fit = (fit_w - horiz_pb - mar.horizontal()).max(0.0);
        // CSS2.1 §10.3.7: an abspos nowrap flex container's min-content width cannot wrap
        // below its preferred width, so don't clip it down to a narrow anchor containing block.
        let keep_unwrapped = style.position == Position::Absolute
            && (style.left.is_auto() || style.right.is_auto())
            && matches!(style.display, Display::Flex | Display::InlineFlex)
            && style.flex_wrap == FlexWrap::Nowrap;
        if keep_unwrapped || style.float != FloatMode::None {
            raw_fit
        } else {
            raw_fit.min((available_w - horiz_pb - mar.horizontal()).max(0.0))
        }
    } else {
        (available_w - horiz_pb - mar.horizontal()).max(0.0)
    };

    if let Some(max_w) = style.max_width.resolve(containing_w) {
        let xw = if style.box_sizing == BoxSizing::BorderBox {
            (max_w - horiz_pb).max(0.0)
        } else {
            max_w.max(0.0)
        };
        content_w = content_w.min(xw);
    } else if let Some(xw) = intrinsic.max {
        content_w = content_w.min(xw.max(0.0));
    }
    if let Some(min_w) = style.min_width.resolve(containing_w) {
        let mw = if style.box_sizing == BoxSizing::BorderBox {
            (min_w - horiz_pb).max(0.0)
        } else {
            min_w.max(0.0)
        };
        content_w = content_w.max(mw);
    } else if let Some(mw) = intrinsic.min {
        content_w = content_w.max(mw.max(0.0));
    }

    // Horizontal auto-margin centering for block boxes within the available slot.
    let total_used = content_w + horiz_pb;
    let remaining = available_w - total_used;
    if remaining > 0.0 && allow_auto_margins {
        match (style.margin_left.is_auto(), style.margin_right.is_auto()) {
            (true, true) => {
                mar.left = remaining * 0.5;
                mar.right = remaining * 0.5;
            }
            (true, false) => {
                mar.left = (remaining - mar.right).max(0.0);
            }
            (false, true) => {
                mar.right = (remaining - mar.left).max(0.0);
            }
            _ => {}
        }
    }

    content_w
}

fn resolve_height_len(len: &LengthVal, containing_h: f32) -> Option<f32> {
    match len {
        LengthVal::Percent(_) | LengthVal::Math(_) if containing_h <= 0.0 => None,
        LengthVal::Calc { percent, .. } if percent.abs() > 1e-6 && containing_h <= 0.0 => None,
        _ => len.resolve(containing_h),
    }
}

fn apply_explicit_height_constraints(
    style: &ComputedStyle,
    containing_h: f32,
    pad: &EdgeSizes,
    bdr: &EdgeSizes,
    auto_content_h: f32,
) -> f32 {
    let vert_pb = pad.vertical() + bdr.vertical();
    let mut h = if let Some(explicit) = resolve_height_len(&style.height, containing_h) {
        if style.box_sizing == BoxSizing::BorderBox {
            (explicit - vert_pb).max(0.0)
        } else {
            explicit.max(0.0)
        }
    } else {
        auto_content_h.max(0.0)
    };

    // CSS2.1 §10.7: apply `max-height` first, then `min-height` (so `min-height` overrides `max-height`)
    if let Some(max_h) = resolve_height_len(&style.max_height, containing_h) {
        let xh = if style.box_sizing == BoxSizing::BorderBox {
            (max_h - vert_pb).max(0.0)
        } else {
            max_h.max(0.0)
        };
        h = h.min(xh);
    }
    if let Some(min_h) = resolve_height_len(&style.min_height, containing_h) {
        let mh = if style.box_sizing == BoxSizing::BorderBox {
            (min_h - vert_pb).max(0.0)
        } else {
            min_h.max(0.0)
        };
        h = h.max(mh);
    }
    if matches!(
        style.display,
        Display::Table | Display::InlineTable | Display::TableCell | Display::TableRow
    ) {
        h.max(auto_content_h)
    } else {
        h
    }
}

fn is_out_of_flow(st: &ComputedStyle) -> bool {
    matches!(st.position, Position::Absolute | Position::Fixed)
}

/// CSS Display 3 Appendix B: elements for which `display: contents` behaves as `display: none`.
fn contents_acts_as_none(doc: &Document, id: NodeId) -> bool {
    let Some(el) = doc.as_element(id) else {
        return false;
    };
    if el.namespace == ferrum_html::Namespace::Svg {
        if el.tag_name == "svg" {
            let parent_is_svg = doc.nodes[id.0]
                .parent
                .and_then(|p| doc.as_element(p))
                .is_some_and(|pe| pe.namespace == ferrum_html::Namespace::Svg);
            return !parent_is_svg;
        }
        return !matches!(el.tag_name.as_str(), "g" | "use" | "tspan" | "a");
    }
    matches!(
        el.tag_name.as_str(),
        "br" | "wbr"
            | "meter"
            | "progress"
            | "canvas"
            | "embed"
            | "object"
            | "audio"
            | "iframe"
            | "img"
            | "video"
            | "frame"
            | "frameset"
            | "input"
            | "textarea"
            | "select"
    )
}

/// Effective used `Display` value in layout (CSS Display 3 §2.5 & Appendix B).
/// Computed `display` stays intact for `getComputedStyle`.
pub(super) fn used_display(doc: &Document, id: NodeId, st: &ComputedStyle) -> Display {
    if st.display == Display::Contents && contents_acts_as_none(doc, id) {
        return Display::None;
    }
    if st.display.is_layout_internal()
        && let Some(el) = doc.as_element(id)
    {
        if st.content_url.is_some() {
            return Display::Inline;
        }
        if el.tag_name == "fieldset" {
            return Display::Block;
        }
        if matches!(
            el.tag_name.as_str(),
            "img"
                | "svg"
                | "canvas"
                | "video"
                | "audio"
                | "input"
                | "button"
                | "textarea"
                | "select"
                | "iframe"
        ) {
            return Display::InlineBlock;
        }
    }
    st.display
}

/// Returns the flat-tree DOM parent element of a text node (crossing `<slot>` /
/// `display: contents` boundaries) so text inherits its DOM parent's computed style.
pub(super) fn text_style_owner(
    doc: &Document,
    styles: &HashMap<NodeId, ComputedStyle>,
    text_id: NodeId,
    fallback_id: NodeId,
) -> NodeId {
    let mut cur = doc.assigned_slot(text_id).or(doc.nodes[text_id.0].parent);
    let mut steps = 0;
    while let Some(p) = cur {
        if steps > 64 {
            break;
        }
        steps += 1;
        if styles.contains_key(&p) {
            return p;
        }
        cur = doc.assigned_slot(p).or(doc.nodes[p.0].parent);
    }
    fallback_id
}

#[derive(Clone, Copy)]
pub(super) enum FlowItem {
    Node(NodeId),
    Pseudo { owner: NodeId, before: bool },
}

/// Flattens `display: contents` wrapper elements (preserving their `::before` and `::after`
/// generated content) and non-replaced inline wrappers containing block children.
fn collect_flow_items(
    doc: &Document,
    styles: &HashMap<NodeId, ComputedStyle>,
    parent_id: NodeId,
    depth: usize,
    out: &mut Vec<FlowItem>,
) {
    collect_flow_items_ex(doc, styles, parent_id, depth, false, out);
}

fn collect_flow_items_ex(
    doc: &Document,
    styles: &HashMap<NodeId, ComputedStyle>,
    parent_id: NodeId,
    depth: usize,
    keep_oof_pseudos: bool,
    out: &mut Vec<FlowItem>,
) {
    if depth > 16 {
        return;
    }
    for cid in doc.flat_children(parent_id) {
        if let NodeKind::Element(el) = &doc.nodes[cid.0].kind
            && let Some(st) = styles.get(&cid)
        {
            if st.display == Display::Contents {
                if contents_acts_as_none(doc, cid) {
                    continue;
                }
                if st
                    .before_block
                    .as_deref()
                    .is_some_and(|b| b.display != Display::None && (keep_oof_pseudos || !is_out_of_flow(b)))
                {
                    out.push(FlowItem::Pseudo {
                        owner: cid,
                        before: true,
                    });
                }
                collect_flow_items_ex(doc, styles, cid, depth + 1, keep_oof_pseudos, out);
                if st
                    .after_block
                    .as_deref()
                    .is_some_and(|a| a.display != Display::None && (keep_oof_pseudos || !is_out_of_flow(a)))
                {
                    out.push(FlowItem::Pseudo {
                        owner: cid,
                        before: false,
                    });
                }
                continue;
            }
            // CSS2.1 §9.2.1.1: unwrap non-replaced inline wrappers containing block children
            // (e.g. Acid1 `<form style="display: inline"><p>...</p><p>...</p></form>`)
            // while preserving their `::before` and `::after` generated flow items.
            if st.display == Display::Inline
                && st.float == FloatMode::None
                && st.content_url.is_none()
                && !is_out_of_flow(st)
                && !matches!(
                    el.tag_name.as_str(),
                    "img"
                        | "svg"
                        | "canvas"
                        | "video"
                        | "audio"
                        | "input"
                        | "textarea"
                        | "select"
                        | "button"
                        | "fieldset"
                        | "object"
                        | "br"
                )
                && has_in_flow_block_descendant(doc, styles, cid, 0)
            {
                if st
                    .before_block
                    .as_deref()
                    .is_some_and(|b| b.display != Display::None && (keep_oof_pseudos || !is_out_of_flow(b)))
                {
                    out.push(FlowItem::Pseudo {
                        owner: cid,
                        before: true,
                    });
                }
                collect_flow_items_ex(doc, styles, cid, depth + 1, keep_oof_pseudos, out);
                if st
                    .after_block
                    .as_deref()
                    .is_some_and(|a| a.display != Display::None && (keep_oof_pseudos || !is_out_of_flow(a)))
                {
                    out.push(FlowItem::Pseudo {
                        owner: cid,
                        before: false,
                    });
                }
                continue;
            }
        }
        out.push(FlowItem::Node(cid));
    }
}

fn has_in_flow_block_descendant(
    doc: &Document,
    styles: &HashMap<NodeId, ComputedStyle>,
    id: NodeId,
    depth: usize,
) -> bool {
    if depth > 8 {
        return false;
    }
    for gc in doc.flat_elements(id) {
        let Some(gst) = styles.get(&gc) else {
            continue;
        };
        if gst.display == Display::Contents {
            if !contents_acts_as_none(doc, gc)
                && has_in_flow_block_descendant(doc, styles, gc, depth + 1)
            {
                return true;
            }
            continue;
        }
        if gst.float == FloatMode::None && !is_out_of_flow(gst) {
            let used = used_display(doc, gc, gst);
            if used.is_block_outside() {
                return true;
            }
            if used == Display::Inline
                && gst.content_url.is_none()
                && doc.as_element(gc).is_some_and(|e| {
                    !matches!(
                        e.tag_name.as_str(),
                        "img"
                            | "svg"
                            | "canvas"
                            | "video"
                            | "audio"
                            | "input"
                            | "textarea"
                            | "select"
                            | "button"
                            | "fieldset"
                            | "object"
                            | "br"
                    )
                })
                && has_in_flow_block_descendant(doc, styles, gc, depth + 1)
            {
                return true;
            }
        }
    }
    false
}

/// Flattens `display: contents` wrapper elements so their DOM node children participate
/// directly in table/other contexts.
fn collect_flow_children(
    doc: &Document,
    styles: &HashMap<NodeId, ComputedStyle>,
    parent_id: NodeId,
    depth: usize,
    out: &mut Vec<NodeId>,
) {
    let mut items = Vec::new();
    collect_flow_items(doc, styles, parent_id, depth, &mut items);
    for item in items {
        if let FlowItem::Node(id) = item {
            out.push(id);
        }
    }
}

fn collect_element_flow_children(
    doc: &Document,
    styles: &HashMap<NodeId, ComputedStyle>,
    parent_id: NodeId,
    depth: usize,
    out: &mut Vec<NodeId>,
) {
    if depth > 16 {
        return;
    }
    for cid in doc.flat_elements(parent_id) {
        if styles.get(&cid).map(|s| s.display) == Some(Display::Contents) {
            if !contents_acts_as_none(doc, cid) {
                collect_element_flow_children(doc, styles, cid, depth + 1, out);
            }
        } else {
            out.push(cid);
        }
    }
}

fn is_inline_level_child(doc: &Document, styles: &HashMap<NodeId, ComputedStyle>, id: NodeId) -> bool {
    match &doc.nodes[id.0].kind {
        NodeKind::Text(t) => !t.is_empty(),
        NodeKind::Element(el) => {
            let Some(st) = styles.get(&id) else {
                return el.tag_name == "br";
            };
            let disp = used_display(doc, id, st);
            if disp == Display::None {
                return false;
            }
            if el.tag_name == "br" {
                return true;
            }
            if is_out_of_flow(st) || st.float != FloatMode::None {
                return false;
            }
            disp.is_inline_outside()
        }
        _ => false,
    }
}

fn is_replaced_or_atomic_inline(
    ctx: &LayoutContext<'_>,
    id: NodeId,
) -> bool {
    let Some(el) = ctx.doc.as_element(id) else {
        return false;
    };
    if el.tag_name == "object" {
        return el
            .get_attr("data")
            .is_some_and(|d| ctx.images.contains_key(d));
    }
    if matches!(
        el.tag_name.as_str(),
        "img"
            | "svg"
            | "canvas"
            | "video"
            | "audio"
            | "input"
            | "button"
            | "fieldset"
            | "textarea"
            | "select"
            | "iframe"
            | "progress"
            | "meter"
    ) {
        return true;
    }
    ctx.styles
        .get(&id)
        .map(|s| s.content_url.is_some() || used_display(ctx.doc, id, s).is_atomic_inline())
        .unwrap_or(false)
}

fn form_control_chrome(style: &ComputedStyle, containing_w: f32) -> (f32, f32) {
    let horizontal = style.padding_left.resolve_or(containing_w, 0.0)
        + style.padding_right.resolve_or(containing_w, 0.0)
        + style.border_left_width
        + style.border_right_width;
    let vertical = style.padding_top.resolve_or(containing_w, 0.0)
        + style.padding_bottom.resolve_or(containing_w, 0.0)
        + style.border_top_width
        + style.border_bottom_width;
    (horizontal, vertical)
}

/// Blink's `normal` line height for form-control text at a given font size
/// (rounded whole CSS pixels, measured against Chrome on Windows).
fn form_control_line_height(font_size: f32) -> f32 {
    (font_size * 1.15 - 1e-4).round()
}

fn is_monospace_control_family(family: &str) -> bool {
    family.split(',').any(|part| {
        let name = part.trim().trim_matches(|c| c == '"' || c == '\'').to_ascii_lowercase();
        matches!(
            name.as_str(),
            "monospace" | "consolas" | "courier new" | "courier" | "lucida console" | "menlo" | "monaco"
        )
    })
}

fn intrinsic_replaced_size(
    ctx: &mut LayoutContext<'_>,
    node_id: NodeId,
    style: &ComputedStyle,
    containing_w: f32,
    containing_h: f32,
) -> Option<(f32, f32)> {
    intrinsic_replaced_size_ex(ctx, node_id, style, containing_w, containing_h, None)
}

fn intrinsic_replaced_size_ex(
    ctx: &mut LayoutContext<'_>,
    node_id: NodeId,
    style: &ComputedStyle,
    containing_w: f32,
    containing_h: f32,
    fill_w: Option<f32>,
) -> Option<(f32, f32)> {
    let el = ctx.doc.as_element(node_id)?;
    let tag = el.tag_name.as_str();

    let mut content_sized_control = false;
    let mut aspect_only_no_intrinsic_size = false;
    let (nat_w, nat_h) = if let Some(ref content_url) = style.content_url {
        if let Some(img) = ctx.images.get(content_url) {
            (img.width as f32, img.height as f32)
        } else {
            (0.0, 0.0)
        }
    } else {
        match tag {
        "iframe" => (300.0, 150.0),
        "audio" => if el.get_attr("controls").is_some() { (300.,54.) } else { (0.,0.) },
        "video" => {
            if let Some(surface)=ctx.doc.media_surfaces.get(&node_id).filter(|s|s.width!=0 && s.height!=0) {
                (surface.width as f32,surface.height as f32)
            } else if let Some(image)=el.get_attr("poster").and_then(|key|ctx.images.get(key)) {
                (image.width as f32,image.height as f32)
            } else {(300.,150.)}
        }
        "object" => {
            if let Some(data) = el.get_attr("data")
                && let Some(img) = ctx.images.get(data)
            {
                (img.width as f32, img.height as f32)
            } else {
                return None;
            }
        }
        "canvas" => {
            if let Some(surf) = ctx.doc.canvas_surfaces.get(&node_id) {
                (surf.width as f32, surf.height as f32)
            } else {
                (300.0, 150.0)
            }
        }
        "img" => {
            let (src, density) = crate::responsive::current_image(ctx.doc,node_id).unwrap_or(("",1.));
            let img_opt = ctx.images.get(src);
            if let Some(img) = img_opt {
                let (hw, hh) = img.has_intrinsic_size();
                if !hw && !hh && el.get_attr("width").is_none() && el.get_attr("height").is_none() {
                    aspect_only_no_intrinsic_size = true;
                }
                (img.width as f32 / density, img.height as f32 / density)
            } else {
                let aw = el
                    .get_attr("width")
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(28.0);
                let ah = el
                    .get_attr("height")
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(22.0);
                (aw, ah)
            }
        }
        "svg" => {
            let mut w = el.get_attr("width").and_then(|s| s.trim_end_matches("px").parse::<f32>().ok());
            let mut h = el.get_attr("height").and_then(|s| s.trim_end_matches("px").parse::<f32>().ok());
            if (w.is_none() || h.is_none())
                && let Some(vb) = el.get_attr("viewBox")
            {
                let nums: Vec<f32> = vb
                    .split(|c: char| c.is_ascii_whitespace() || c == ',')
                    .filter_map(|x| x.parse::<f32>().ok().filter(|n| n.is_finite()))
                    .collect();
                if nums.len() >= 4 && nums[2] > 0.0 && nums[3] > 0.0 {
                    w = w.or(Some(nums[2]));
                    h = h.or(Some(nums[3]));
                }
            }
            (w.unwrap_or(24.0), h.unwrap_or(24.0))
        }
        "input" => {
            let itype = el.get_attr("type").unwrap_or("text").to_ascii_lowercase();
            match itype.as_str() {
                "checkbox" | "radio" => (16.0, 16.0),
                "range" => {
                    if el
                        .get_attr("orient")
                        .is_some_and(|v| v.eq_ignore_ascii_case("vertical"))
                    {
                        (20.0, 129.0)
                    } else {
                        (129.0, 20.0)
                    }
                }
                "image" => {
                    let src = el.get_attr("src").unwrap_or("");
                    if let Some(img) = ctx.images.get(src) {
                        (img.width as f32, img.height as f32)
                    } else {
                        let aw = el
                            .get_attr("width")
                            .and_then(|s| s.trim_end_matches("px").parse::<f32>().ok())
                            .unwrap_or(24.0);
                        let ah = el
                            .get_attr("height")
                            .and_then(|s| s.trim_end_matches("px").parse::<f32>().ok())
                            .unwrap_or(24.0);
                        (aw, ah)
                    }
                }
                "submit" | "button" | "reset" => {
                    content_sized_control = true;
                    let label = if itype == "button" || el.get_attr("value").is_some() || !el.input_value.is_empty() {
                        el.input_value.as_str()
                    } else if itype == "reset" {
                        "Reset"
                    } else {
                        "Submit"
                    };
                    let tw = ctx.fonts.measure_style(label, &style);
                    let h = if style.has_normal_line_height() {
                        form_control_line_height(style.font_size)
                    } else {
                        style.line_height
                    };
                    (tw, h)
                }
                "hidden" => return Some((0.0, 0.0)),
                _ => {
                    let size_chars = el
                        .get_attr("size")
                        .and_then(|s| s.parse::<f32>().ok())
                        .unwrap_or(20.0);
                    let font_size = style.font_size;
                    let line_height = form_control_line_height(font_size);
                    let mono = is_monospace_control_family(&style.font_family);
                    let char_width = if mono {
                        ctx.fonts.measure_style("0", &style)
                    } else {
                        // Blink rounds the proportional average character width.
                        (font_size * 0.5).round()
                    };
                    let extra = if mono { font_size * 0.6 } else { (font_size * 13.0 / 6.0).round() };
                    let content_w = (size_chars * char_width + extra).round();
                    let (chrome_w, chrome_h) = form_control_chrome(style, containing_w);
                    (content_w + chrome_w, line_height + chrome_h)
                }
            }
        }
        "progress" => (style.font_size * 10.0, style.font_size),
        "meter" => (style.font_size * 5.0, style.font_size),
        "textarea" => {
            let cols = el
                .get_attr("cols")
                .and_then(|s| s.parse::<f32>().ok())
                .unwrap_or(20.0);
            let rows = el
                .get_attr("rows")
                .and_then(|s| s.parse::<f32>().ok())
                .unwrap_or(2.0);
            let font_size = style.font_size;
            let line_height = form_control_line_height(font_size);
            let mono = is_monospace_control_family(&style.font_family);
            let char_width = if mono {
                ctx.fonts.measure_style("0", &style)
            } else {
                (font_size * 0.5).round()
            };
            let content_w = (cols * char_width + line_height).ceil();
            let content_h = rows * line_height;
            let (chrome_w, chrome_h) = form_control_chrome(style, containing_w);
            (content_w + chrome_w, content_h + chrome_h)
        }
        "select" => {
            content_sized_control = true;
            let text_w = crate::controls::select_intrinsic_label_width(
                ctx.doc,
                ctx.styles,
                ctx.fonts,
                node_id,
                el,
                style,
            );
            let min_text_w = if text_w > 0.0 {
                text_w
            } else if style.appearance_none {
                0.0
            } else {
                16.0
            };
            let nat_h = if style.appearance_none {
                style.line_height.max(style.font_size)
            } else if style.has_normal_line_height() {
                form_control_line_height(style.font_size)
                    + if style.font_size >= 16.0 { 1.0 } else { 2.0 }
            } else {
                style.line_height
            };
            if style.appearance_none {
                (min_text_w, nat_h)
            } else {
                // Chrome sizes a closed select as ceil(label + inset + arrow)
                // including the border, independent of padding.
                let border_w = style.border_left_width + style.border_right_width;
                ((min_text_w + 22.0).ceil() - border_w, nat_h)
            }
        }
        _ => return None,
        }
    };

    let horiz_pb = style.padding_left.resolve_or(containing_w, 0.0)
        + style.padding_right.resolve_or(containing_w, 0.0)
        + style.border_left_width
        + style.border_right_width;
    let vert_pb = style.padding_top.resolve_or(containing_w, 0.0)
        + style.padding_bottom.resolve_or(containing_w, 0.0)
        + style.border_top_width
        + style.border_bottom_width;

    let exp_w = style.width.resolve(containing_w).map(|w| {
        if style.box_sizing == BoxSizing::BorderBox {
            (w - horiz_pb).max(0.0)
        } else {
            w.max(0.0)
        }
    });
    let exp_h = resolve_height_len(&style.height, containing_h).map(|h| {
        if style.box_sizing == BoxSizing::BorderBox {
            (h - vert_pb).max(0.0)
        } else {
            h.max(0.0)
        }
    });

    let is_image_input = tag == "input"
        && el
            .get_attr("type")
            .is_some_and(|t| t.eq_ignore_ascii_case("image"));
    let is_media_replaced =
        matches!(tag, "img" | "svg" | "video" | "canvas" | "object") || is_image_input;
    let is_form_control = matches!(tag, "input" | "textarea") && !is_image_input && !content_sized_control;
    // Progress and meter have a 1em intrinsic height independent of their
    // width; a width-only override must not clamp the height to 12/16px
    // (Chrome 159: `font-size:10px;width:200px` stays 10px tall).
    let is_progress_or_meter = matches!(tag, "progress" | "meter");

    let aspect = style.aspect_ratio
        .unwrap_or_else(|| if nat_h > 0.01 { nat_w / nat_h } else { 1.0 });
    let ratio_box = style.aspect_ratio.is_some() && style.box_sizing == BoxSizing::BorderBox;
    let (mut w, mut h) = match (exp_w, exp_h) {
        (w, h) if content_sized_control => (w.unwrap_or(nat_w), h.unwrap_or(nat_h)),
        (Some(ew), Some(eh)) => (ew, eh),
        (Some(ew), None) => {
            if is_media_replaced && aspect > 0.01 {
                let height = if ratio_box { ((ew+horiz_pb)/aspect-vert_pb).max(0.) } else { ew/aspect };
                (ew,height)
            } else if is_progress_or_meter {
                (ew, (nat_h - vert_pb).max(0.0))
            } else {
                let min_content_h = if is_form_control || content_sized_control { 12.0 } else { 16.0 };
                (ew, (nat_h - vert_pb).max(min_content_h))
            }
        }
        (None, Some(eh)) => {
            if is_media_replaced {
                let width = if ratio_box { ((eh+vert_pb)*aspect-horiz_pb).max(0.) } else { eh*aspect };
                (width,eh)
            } else if is_form_control {
                ((nat_w - horiz_pb).max(16.0), eh)
            } else {
                (nat_w, eh)
            }
        }
        (None, None) => {
            if is_form_control {
                ((nat_w - horiz_pb).max(12.0), (nat_h - vert_pb).max(12.0))
            } else if aspect_only_no_intrinsic_size {
                // SVG with `viewBox` only (intrinsic aspect ratio, no intrinsic width or height):
                // per CSS Sizing 3 §5.1 & CSS 2.1 §10.3.2, min-content contribution (`containing_w <= 0`)
                // is `0px`, inline default object width is `300px`, and block/flex/grid fill-available
                // uses the available content width (`fill_w` when shrink-to-fit constrained, else `containing_w`).
                let avail_w = fill_w.unwrap_or(containing_w);
                let used_w = if avail_w <= 0.0 && containing_w <= 0.0 {
                    0.0
                } else if style.display.is_block_outside() || fill_w.is_some() {
                    let mh = style.margin_left.resolve_or(containing_w, 0.0)
                        + style.margin_right.resolve_or(containing_w, 0.0);
                    (avail_w - horiz_pb - mh).max(0.0)
                } else {
                    300.0
                };
                let used_h = if aspect > 0.01 { used_w / aspect } else { used_w * 0.5 };
                (used_w, used_h)
            } else {
                (nat_w, nat_h)
            }
        }
    };

    let intr_w = if let Some(eh) = exp_h {
        if is_media_replaced {
            if ratio_box {
                ((eh + vert_pb) * aspect - horiz_pb).max(0.0)
            } else {
                eh * aspect
            }
        } else if is_form_control {
            (nat_w - horiz_pb).max(16.0)
        } else {
            nat_w
        }
    } else if is_form_control {
        (nat_w - horiz_pb).max(12.0)
    } else {
        nat_w
    }
    .max(0.0);

    let is_media_box = matches!(tag, "img" | "svg" | "video" | "canvas") || is_image_input;
    let resolved_max_w = style
        .max_width
        .resolve(containing_w)
        .map(|max_w| {
            if style.box_sizing == BoxSizing::BorderBox {
                (max_w - horiz_pb).max(0.0)
            } else {
                max_w.max(0.0)
            }
        })
        .or_else(|| style.max_width_intrinsic.is_intrinsic().then_some(intr_w));
    if let Some(mw) = resolved_max_w
        && w > mw
        && mw > 0.0
    {
        if is_media_box && exp_h.is_none() && w > 0.01 {
            h *= mw / w;
        }
        w = mw;
    }
    if let Some(max_h) = resolve_height_len(&style.max_height, containing_h) {
        let mh = if style.box_sizing == BoxSizing::BorderBox {
            (max_h - vert_pb).max(0.0)
        } else {
            max_h.max(0.0)
        };
        if h > mh && mh > 0.0 {
            if is_media_box && exp_w.is_none() && h > 0.01 {
                w *= mh / h;
            }
            h = mh;
        }
    }
    let resolved_min_w = style
        .min_width
        .resolve(containing_w)
        .map(|min_w| {
            if style.box_sizing == BoxSizing::BorderBox {
                (min_w - horiz_pb).max(0.0)
            } else {
                min_w.max(0.0)
            }
        })
        .or_else(|| style.min_width_intrinsic.is_intrinsic().then_some(intr_w));
    if let Some(mw) = resolved_min_w
        && w < mw
    {
        if is_media_box && exp_h.is_none() && w > 0.01 {
            h *= mw / w;
        }
        w = mw;
    }
    if let Some(min_h) = resolve_height_len(&style.min_height, containing_h) {
        let mh = if style.box_sizing == BoxSizing::BorderBox {
            (min_h - vert_pb).max(0.0)
        } else {
            min_h.max(0.0)
        };
        if h < mh {
            if is_media_box && exp_w.is_none() && h > 0.01 {
                w *= mh / h;
            }
            h = mh;
        }
    }

    Some((w.max(0.0), h.max(0.0)))
}

fn is_css_collapsible_ws(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0C')
}

fn measure_intrinsic_width(ctx: &mut LayoutSession<'_, '_>, node_id: NodeId) -> f32 {
    measure_intrinsic_width_inner(ctx, node_id, true, false)
}

fn measure_intrinsic_width_inner(
    ctx: &mut LayoutSession<'_, '_>,
    node_id: NodeId,
    is_root: bool,
    ignore_self_width: bool,
) -> f32 {
    if ctx.depth >= 256 || ferrum_platform::stack_is_low() {
        return 0.0;
    }
    let Some(st) = ctx.styles.get(&node_id).cloned() else {
        return 0.0;
    };
    if st.display == Display::None {
        return 0.0;
    }
    // Skip out-of-flow descendants when measuring an ancestor, WITHOUT poisoning the cache
    // so the out-of-flow element itself can still be shrink-wrapped when `is_root == true`!
    if !is_root && is_out_of_flow(&st) {
        return 0.0;
    }
    let width_applies = st.display != Display::Inline
        || st.float != FloatMode::None
        || is_out_of_flow(&st);
    if !is_root
        && !ignore_self_width
        && width_applies
        && st.width.is_auto()
        && st.width_intrinsic == IntrinsicSize::MinContent
        && !matches!(st.white_space, WhiteSpace::Nowrap | WhiteSpace::Pre)
        && st.container_type == ferrum_css::ContainerType::Normal
    {
        ctx.depth += 1;
        let w = min_width_contribution(ctx, node_id, true, false, false);
        ctx.depth -= 1;
        return w;
    }
    if !ignore_self_width && let Some(&cached) = ctx.intrinsic_cache.get(&node_id) {
        return cached;
    }
    let (pad, bdr, mar) = resolve_edges(&st, ctx.viewport_w);
    let extra = pad.horizontal() + bdr.horizontal() + mar.horizontal();

    let (vw, vh) = (ctx.viewport_w, ctx.viewport_h);
    // CSS Sizing Level 3 §4.1: percentage widths cannot resolve against an indefinite
    // intrinsic container (e.g. `<svg style="width: 100%; height: 38px">` inside an auto-width flex item).
    let indefinite = |length:&LengthVal| match length {
        LengthVal::Percent(_) | LengthVal::Math(_) | LengthVal::Calc { .. } => true,
        _ => false,
    };
    let st_intr = if ignore_self_width
        || indefinite(&st.width) || indefinite(&st.height)
        || indefinite(&st.max_width) || indefinite(&st.max_height)
        || indefinite(&st.min_width) || indefinite(&st.min_height)
    {
        let mut s = st.clone();
        if ignore_self_width || indefinite(&st.width) {
            s.width = LengthVal::Auto;
            if ignore_self_width {
                s.width_intrinsic = IntrinsicSize::None;
            }
        }
        if indefinite(&st.height) { s.height = LengthVal::Auto; }
        if ignore_self_width || indefinite(&st.max_width) {
            s.max_width = LengthVal::None;
            if ignore_self_width {
                s.max_width_intrinsic = IntrinsicSize::None;
            }
        }
        if indefinite(&st.max_height) { s.max_height = LengthVal::None; }
        // Cyclic percentage min constraints contribute zero while the
        // containing block is being sized intrinsically (e.g. a text input
        // with `min-width: calc(100% + 32px)` inside a shrink-to-fit dialog).
        if ignore_self_width || indefinite(&st.min_width) {
            s.min_width = LengthVal::Auto;
            if ignore_self_width {
                s.min_width_intrinsic = IntrinsicSize::None;
            }
        }
        if indefinite(&st.min_height) { s.min_height = LengthVal::Auto; }
        s
    } else {
        st.clone()
    };
    if let Some((rw, _)) = intrinsic_replaced_size(ctx, node_id, &st_intr, vw, vh) {
        let mut w = rw + extra;
        if !ignore_self_width
            && width_applies
            && (st.max_width_intrinsic.is_intrinsic() || st.min_width_intrinsic.is_intrinsic())
        {
            let mut unconstrained = st_intr.clone();
            unconstrained.width = LengthVal::Auto;
            unconstrained.width_intrinsic = IntrinsicSize::None;
            unconstrained.min_width = LengthVal::Auto;
            unconstrained.min_width_intrinsic = IntrinsicSize::None;
            unconstrained.max_width = LengthVal::None;
            unconstrained.max_width_intrinsic = IntrinsicSize::None;
            let raw_outer = intrinsic_replaced_size(ctx, node_id, &unconstrained, vw, vh)
                .map(|(urw, _)| urw + extra)
                .unwrap_or(w);
            w = apply_intrinsic_max_constraints(ctx, node_id, &st, mar, extra, Some(raw_outer), w);
        }
        if !ignore_self_width {
            ctx.intrinsic_cache.insert(node_id, w);
        }
        return w;
    }
    // CSS2.1 §10.2: `width` does not apply to non-replaced `display: inline` elements
    // unless floated or out-of-flow (which compute `display: block` per §9.7).
    let definite_w = if ignore_self_width {
        None
    } else {
        match &st.width {
            w if indefinite(w) => None,
            _ => st.width.resolve(ctx.viewport_w),
        }
    };
    if width_applies && let Some(ew) = definite_w {
        let mut w = if st.box_sizing == BoxSizing::BorderBox {
            ew + mar.horizontal()
        } else {
            ew + extra
        };
        if st.max_width_intrinsic.is_intrinsic() || st.min_width_intrinsic.is_intrinsic() {
            w = apply_intrinsic_max_constraints(ctx, node_id, &st, mar, extra, None, w);
        }
        ctx.intrinsic_cache.insert(node_id, w);
        return w;
    }

    if st.container_type != ferrum_css::ContainerType::Normal && width_applies {
        let floor = if ignore_self_width { 0. } else { st.min_width.resolve_or(0., 0.) };
        return if st.box_sizing == BoxSizing::BorderBox {
            (floor + mar.horizontal()).max(extra)
        } else { floor.max(0.) + extra };
    }
    if matches!(st.display, Display::Grid | Display::InlineGrid) {
        ctx.depth += 1;
        let content_w = measure_grid_intrinsic_width(ctx, node_id, &st, false);
        ctx.depth -= 1;
        let raw_outer = content_w + extra;
        let result = if !ignore_self_width && width_applies {
            apply_intrinsic_max_constraints(ctx, node_id, &st, mar, extra, Some(raw_outer), raw_outer)
        } else {
            raw_outer
        };
        if !ignore_self_width {
            ctx.intrinsic_cache.insert(node_id, result);
        }
        return result;
    }
    if st.display.is_table() {
        ctx.depth += 1;
        let content_w = table::intrinsic_width(ctx, node_id, &st, false);
        ctx.depth -= 1;
        let raw_outer = content_w + extra;
        let result = if !ignore_self_width && width_applies {
            apply_intrinsic_max_constraints(ctx, node_id, &st, mar, extra, Some(raw_outer), raw_outer)
        } else {
            raw_outer
        };
        if !ignore_self_width {
            ctx.intrinsic_cache.insert(node_id, result);
        }
        return result;
    }
    if st.writing_mode.is_vertical()
        && !st.display.is_table()
        && !matches!(
            st.display,
            Display::Grid | Display::InlineGrid | Display::Flex | Display::InlineFlex
        )
    {
        let content_w = measure_vertical_block_width(ctx, node_id, &st);
        let raw_outer = content_w + extra;
        let result = if !ignore_self_width && width_applies {
            apply_intrinsic_max_constraints(ctx, node_id, &st, mar, extra, Some(raw_outer), raw_outer)
        } else {
            raw_outer
        };
        if !ignore_self_width {
            ctx.intrinsic_cache.insert(node_id, result);
        }
        return result;
    }
    let raw_outer = measure_unwrapped_flow(ctx, node_id, &st, false) + extra;
    let result = if !ignore_self_width && width_applies {
        apply_intrinsic_max_constraints(ctx, node_id, &st, mar, extra, Some(raw_outer), raw_outer)
    } else {
        raw_outer
    };
    if !ignore_self_width {
        ctx.intrinsic_cache.insert(node_id, result);
    }
    result
}

/// Horizontal block-size contribution of a vertical writing-mode container:
/// block children stack side-by-side along the block axis, while each inline
/// batch occupies one line-height column per hard line break.
fn measure_vertical_block_width(
    ctx: &mut LayoutSession<'_, '_>,
    node_id: NodeId,
    st: &ComputedStyle,
) -> f32 {
    ctx.depth += 1;
    let thickness = if st.line_height.is_finite() && st.line_height > 0.0 {
        st.line_height
    } else {
        (st.font_size * 1.2).max(1.0)
    };
    let mut children = Vec::new();
    collect_flow_items_ex(ctx.doc, ctx.styles, node_id, 0, true, &mut children);
    let mut total = 0.0f32;
    let mut in_inline = false;
    let mut has_inline_content = false;
    for item in children {
        match item {
            FlowItem::Pseudo { .. } => {
                in_inline = true;
                has_inline_content = true;
            }
            FlowItem::Node(id) => match &ctx.doc.nodes[id.0].kind {
                NodeKind::Text(t) => {
                    if !t.chars().all(is_css_collapsible_ws) {
                        in_inline = true;
                        has_inline_content = true;
                    }
                }
                NodeKind::Element(el) => {
                    if el.tag_name == "br" {
                        total += thickness;
                        in_inline = false;
                        has_inline_content = false;
                        continue;
                    }
                    let Some(cst) = ctx.styles.get(&id).cloned() else {
                        continue;
                    };
                    if cst.display == Display::None || is_out_of_flow(&cst) {
                        continue;
                    }
                    if is_inline_level_child(ctx.doc, ctx.styles, id) {
                        in_inline = true;
                        has_inline_content = true;
                    } else {
                        if in_inline && has_inline_content {
                            total += thickness;
                            in_inline = false;
                            has_inline_content = false;
                        }
                        total += measure_intrinsic_width(ctx, id);
                    }
                }
                _ => {}
            },
        }
    }
    if in_inline && has_inline_content {
        total += thickness;
    }
    ctx.depth -= 1;
    total
}

// The parent keeps inline siblings on one line. An atomic inline has its
// own formatting context: its contents can still wrap at min-content size.
fn measure_unwrapped_flow(
    ctx: &mut LayoutSession<'_, '_>,
    node_id: NodeId,
    st: &ComputedStyle,
    minimum: bool,
) -> f32 {
    ctx.depth += 1;
    let mut sum_inline = 0.0f32;
    // At inline boundaries the trailing space of one text run collapses
    // with the first space of the next, even through nested spans. Keep
    // edge widths separate from the intrinsic content until both neighbors
    // are known, as in layout_inline_run_group.
    let mut leading = 0.0f32;
    let mut pending = 0.0f32;
    let mut max_block = 0.0f32;
    let mut children = Vec::new();
    collect_flow_items(ctx.doc, ctx.styles, node_id, 0, &mut children);
    let flex = matches!(st.display, Display::Flex | Display::InlineFlex);
    let is_row_flex = flex && matches!(st.flex_direction, FlexDirection::Row | FlexDirection::RowReverse);
    let mut in_flex_text_run = false;
    if let Some((pseudo, text)) = generated::part(st, true) {
        let is_contents = pseudo.display == Display::Contents;
        generated::intrinsic_pseudo(
            ctx.fonts,
            pseudo,
            text,
            flex && !is_contents,
            &mut sum_inline,
            &mut leading,
            &mut pending,
        );
        if flex && is_contents && !text.is_empty() {
            in_flex_text_run = true;
        }
    }
    for item in children {
        match item {
            FlowItem::Pseudo { owner, before } => {
                if let Some(ost) = ctx.ctx.styles.get(&owner)
                    && let Some((pseudo, text)) = generated::part(ost, before)
                {
                    let is_contents = pseudo.display == Display::Contents;
                    if flex && !is_contents {
                        in_flex_text_run = false;
                        pending = 0.;
                    }
                    generated::intrinsic_pseudo(
                        ctx.ctx.fonts,
                        pseudo,
                        text,
                        flex && !is_contents,
                        &mut sum_inline,
                        &mut leading,
                        &mut pending,
                    );
                    if flex && is_contents && !text.is_empty() {
                        in_flex_text_run = true;
                    }
                }
            }
            FlowItem::Node(child) => match &ctx.ctx.doc.nodes[child.0].kind {
                // Flexbox §4: leading/isolated whitespace outside a contiguous text run
                // does not create an anonymous flex item, while spaces inside a contiguous
                // run (including across `display: contents` boundaries) are preserved.
                NodeKind::Text(t) if flex && !in_flex_text_run && t.chars().all(is_css_collapsible_ws) => {
                    continue;
                }
                NodeKind::Text(t) => {
                    let owner = text_style_owner(ctx.ctx.doc, ctx.ctx.styles, child, node_id);
                    let run_style = ctx.ctx.styles.get(&owner).unwrap_or(st);
                    let slice = if flex && !in_flex_text_run {
                        if sum_inline > 0. && is_row_flex {
                            sum_inline += st.column_gap;
                        }
                        pending = 0.;
                        t.trim_start_matches(is_css_collapsible_ws)
                    } else {
                        t.as_str()
                    };
                    let before_sum = sum_inline;
                    generated::intrinsic_text(
                        ctx.ctx.fonts,
                        run_style,
                        slice,
                        false,
                        &mut sum_inline,
                        &mut leading,
                        &mut pending,
                    );
                    if flex && (sum_inline > before_sum || !slice.chars().all(is_css_collapsible_ws)) {
                        in_flex_text_run = true;
                    }
                }
                NodeKind::Element(_) => {
                    if ctx.styles.get(&child).is_none_or(|s| {
                        used_display(ctx.doc, child, s) == Display::None || is_out_of_flow(s)
                    }) {
                        continue;
                    }
                    if flex {
                        in_flex_text_run = false;
                        pending = 0.;
                    }
                    if ctx.doc.as_element(child).is_some_and(|e| e.tag_name == "br") {
                        max_block = max_block.max(sum_inline);
                        sum_inline = 0.;
                        leading = 0.;
                        pending = 0.;
                        continue;
                    }
                    let cw = if minimum && ctx.styles.get(&child).is_some_and(|s| {
                        s.display.is_atomic_inline() || s.display == Display::Inline
                            && matches!(s.white_space, WhiteSpace::Nowrap | WhiteSpace::Pre)
                    }) {
                        min_content_width(ctx, child)
                    } else {
                        measure_intrinsic_width_inner(ctx, child, false, false)
                    };
                    // A column's flex items are blockified. Adding the widths
                    // of inline siblings would make a shrink-to-fit dialog as wide
                    // as all of its labels laid out on a single line.
                    if is_row_flex || !flex && is_inline_level_child(ctx.doc, ctx.styles, child) {
                        if sum_inline > 0. && is_row_flex && cw > 0. { sum_inline += st.column_gap; }
                        if !flex {
                            let (before, after) = ctx.inline_spaces.get(&child).copied().unwrap_or_default();
                            pending = pending.max(before);
                            if cw > 0. {
                                if sum_inline > 0. { sum_inline += pending; } else { leading = leading.max(pending); }
                                pending = after;
                            } else {
                                pending = pending.max(after);
                            }
                        }
                        sum_inline += cw;
                    } else {
                        max_block = max_block.max(cw).max(sum_inline);
                        sum_inline = 0.;
                        pending = 0.;
                    }
                }
                _ => {}
            },
        }
    }
    if let Some((pseudo, text)) = generated::part(st, false) {
        let is_contents = pseudo.display == Display::Contents;
        generated::intrinsic_pseudo(
            ctx.fonts,
            pseudo,
            text,
            flex && !is_contents,
            &mut sum_inline,
            &mut leading,
            &mut pending,
        );
    }
    ctx.depth -= 1;
    if st.display == Display::Inline && (leading > 0. || pending > 0.) {
        ctx.inline_spaces.insert(node_id, (leading,pending));
    }
    sum_inline.max(max_block)
}

fn apply_intrinsic_max_constraints(
    ctx: &mut LayoutSession<'_, '_>,
    node_id: NodeId,
    st: &ComputedStyle,
    mar: EdgeSizes,
    extra: f32,
    mut raw_outer: Option<f32>,
    mut result: f32,
) -> f32 {
    let indefinite = |length: &LengthVal| {
        matches!(
            length,
            LengthVal::Percent(_) | LengthVal::Math(_) | LengthVal::Calc { .. }
        )
    };
    let mut get_raw_max = |ctx: &mut LayoutSession<'_, '_>| -> f32 {
        *raw_outer.get_or_insert_with(|| measure_intrinsic_width_inner(ctx, node_id, true, true))
    };
    if !indefinite(&st.max_width)
        && let Some(xw) = st.max_width.resolve(ctx.viewport_w)
    {
        let cap = if st.box_sizing == BoxSizing::BorderBox {
            (xw + mar.horizontal()).max(extra)
        } else {
            xw + extra
        };
        result = result.min(cap);
    } else {
        match st.max_width_intrinsic {
            IntrinsicSize::None | IntrinsicSize::Stretch | IntrinsicSize::StretchFn => {}
            IntrinsicSize::MaxContent | IntrinsicSize::Content | IntrinsicSize::FitContent => {
                let cap = get_raw_max(ctx);
                result = result.min(cap);
            }
            IntrinsicSize::FitContentFn => {
                let max_c = get_raw_max(ctx);
                let min_c = intrinsic_min_content_box_width(ctx, node_id, st, true) + extra;
                let cap = st
                    .get_sizing_fn("max-width")
                    .and_then(|l| match l {
                        LengthVal::Px(p) => Some(*p + extra),
                        _ => None,
                    })
                    .map_or(max_c, |arg| max_c.min(arg.max(min_c)));
                result = result.min(cap);
            }
            IntrinsicSize::MinContent => {
                let cap = intrinsic_min_content_box_width(ctx, node_id, st, true) + extra;
                result = result.min(cap);
            }
        }
    }
    if !indefinite(&st.min_width)
        && let Some(mw) = st.min_width.resolve(ctx.viewport_w)
    {
        let floor = if st.box_sizing == BoxSizing::BorderBox {
            (mw + mar.horizontal()).max(extra)
        } else {
            mw + extra
        };
        result = result.max(floor);
    } else {
        match st.min_width_intrinsic {
            IntrinsicSize::None | IntrinsicSize::Stretch | IntrinsicSize::StretchFn => {}
            IntrinsicSize::MaxContent | IntrinsicSize::Content | IntrinsicSize::FitContent => {
                let floor = get_raw_max(ctx);
                result = result.max(floor);
            }
            IntrinsicSize::FitContentFn => {
                let max_c = get_raw_max(ctx);
                let min_c = intrinsic_min_content_box_width(ctx, node_id, st, true) + extra;
                let floor = st
                    .get_sizing_fn("min-width")
                    .and_then(|l| match l {
                        LengthVal::Px(p) => Some(*p + extra),
                        _ => None,
                    })
                    .map_or(min_c, |arg| max_c.min(arg.max(min_c)));
                result = result.max(floor);
            }
            IntrinsicSize::MinContent => {
                let floor = intrinsic_min_content_box_width(ctx, node_id, st, true) + extra;
                result = result.max(floor);
            }
        }
    }
    result
}

fn apply_intrinsic_min_constraints(
    ctx: &mut LayoutSession<'_, '_>,
    id: NodeId,
    style: &ComputedStyle,
    horizontal_pb: f32,
    raw_min: f32,
) -> f32 {
    let mut content = raw_min;
    // An absolute max-width constrains the intrinsic contribution. A
    // cyclic percentage is resolved later against the resulting float.
    if let LengthVal::Px(max) = style.max_width {
        let cap = if style.box_sizing == BoxSizing::BorderBox {
            max - horizontal_pb
        } else {
            max
        };
        content = content.min(cap.max(0.));
    } else {
        match style.max_width_intrinsic {
            IntrinsicSize::None | IntrinsicSize::Stretch | IntrinsicSize::StretchFn => {}
            IntrinsicSize::MinContent | IntrinsicSize::FitContent | IntrinsicSize::FitContentFn => {
                content = content.min(raw_min);
            }
            IntrinsicSize::MaxContent | IntrinsicSize::Content => {
                let cap = intrinsic_max_content_box_width(ctx, id, style, true);
                content = content.min(cap);
            }
        }
    }
    // The automatic minimum size of a flex/grid item includes its own
    // min-width constraint (e.g. Market footer columns rely on a 280px
    // minimum so flex shrinking never squeezes a grid below its columns).
    if let Some(min_w) = style.min_width.resolve(0.0) {
        let floor = if style.box_sizing == BoxSizing::BorderBox {
            (min_w - horizontal_pb).max(0.0)
        } else {
            min_w.max(0.0)
        };
        content = content.max(floor);
    } else {
        match style.min_width_intrinsic {
            IntrinsicSize::None | IntrinsicSize::Stretch | IntrinsicSize::StretchFn => {}
            IntrinsicSize::MinContent | IntrinsicSize::FitContent | IntrinsicSize::FitContentFn => {
                content = content.max(raw_min);
            }
            IntrinsicSize::MaxContent | IntrinsicSize::Content => {
                let floor = intrinsic_max_content_box_width(ctx, id, style, true);
                content = content.max(floor);
            }
        }
    }
    content
}

fn measure_grid_item(ctx: &mut LayoutSession<'_, '_>, cid: NodeId, min_only: bool) -> f32 {
    if min_only {
        min_content_width(ctx, cid)
    } else {
        measure_intrinsic_width_inner(ctx, cid, false, false)
    }
}

fn measure_grid_intrinsic_width(
    ctx: &mut LayoutSession<'_, '_>,
    node_id: NodeId,
    st: &ComputedStyle,
    min_only: bool,
) -> f32 {
    let items = collect_box_flow_children(ctx, node_id, st);
    if let Some(min_px) = st.grid_auto_fit_min {
        if min_only {
            return min_px.max(0.0);
        }
        let n = items.len().max(1);
        return (n as f32) * min_px + (n.saturating_sub(1) as f32) * st.column_gap;
    }
    grid::intrinsic_columns(ctx, st, &items, min_only)
}

/// Minimum inline space before unbreakable text or a replaced element
/// would overflow. Percentages are indefinite during intrinsic measurement.
fn min_content_width(ctx: &mut LayoutSession<'_, '_>, id: NodeId) -> f32 {
    min_width_contribution(ctx, id, true, false, false)
}

fn min_content_width_root(ctx: &mut LayoutSession<'_, '_>, id: NodeId, ignore_self_width: bool) -> f32 {
    min_width_contribution(ctx, id, true, true, ignore_self_width)
}

// Flexbox §4.5 uses the content size capped by the specified size. A
// definite width contributes to the parent's intrinsic measurement but
// isn't itself the minimum of an item that is allowed to shrink.
fn flex_min_content_width(ctx: &mut LayoutSession<'_, '_>, id: NodeId) -> f32 {
    let fixed = ctx.styles.get(&id).is_some_and(|s| matches!(s.width, LengthVal::Px(_)));
    min_width_contribution(ctx, id, !fixed, false, false)
}

fn min_width_contribution(
    ctx: &mut LayoutSession<'_, '_>,
    id: NodeId,
    preferred: bool,
    is_root: bool,
    ignore_self_width: bool,
) -> f32 {
    if ctx.depth >= 256 || ferrum_platform::stack_is_low() {
        return 0.;
    }
    let Some(style) = ctx.styles.get(&id).cloned() else { return 0. };
    if style.display == Display::None || (!is_root && is_out_of_flow(&style)) {
        return 0.;
    }
    let width_applies = style.display != Display::Inline
        || style.float != FloatMode::None
        || is_out_of_flow(&style);
    if !is_root
        && !ignore_self_width
        && preferred
        && width_applies
        && style.width.is_auto()
        && style.width_intrinsic == IntrinsicSize::MaxContent
    {
        ctx.depth += 1;
        let w = measure_intrinsic_width_inner(ctx, id, false, false);
        ctx.depth -= 1;
        return w;
    }
    if preferred && !ignore_self_width && let Some(&width) = ctx.min_cache.get(&id) {
        return width;
    }
    // CSS Sizing 3 §5.2.1. A cyclic percentage contributes its value at
    // zero to the minimum of a replaced item. Only the maximum contribution
    // treats it as auto. In particular SVGs can shrink in nested flex rows.
    if is_replaced_or_atomic_inline(ctx, id) {
        let (pad, border, margin) = resolve_edges(&style, 0.);
        let edges = pad.horizontal() + border.horizontal();
        let content = |size: f32| {
            if style.box_sizing == BoxSizing::BorderBox { (size - edges).max(0.) }
            else { size.max(0.) }
        };
        let eff_style = if ignore_self_width {
            let mut s = style.clone();
            s.width = LengthVal::Auto;
            s.width_intrinsic = IntrinsicSize::None;
            s.min_width = LengthVal::Auto;
            s.min_width_intrinsic = IntrinsicSize::None;
            s.max_width = LengthVal::None;
            s.max_width_intrinsic = IntrinsicSize::None;
            s
        } else {
            style.clone()
        };
        if let Some((width, _)) = intrinsic_replaced_size(ctx, id, &eff_style, 0., 0.) {
            let cap = if ignore_self_width { f32::INFINITY } else { style.max_width.resolve(0.).map(content).unwrap_or(f32::INFINITY) };
            let mut floor = if ignore_self_width { 0. } else { content(style.min_width.resolve_or(0., 0.)) };
            if let Some(min_h) = style.min_height.resolve(0.).filter(|h| *h > 0.)
                && ctx.doc.as_element(id).is_some_and(|e|
                    matches!(e.tag_name.as_str(), "img" | "video" | "canvas" | "object" | "svg"))
            {
                let mut transferred = eff_style.clone();
                transferred.width = LengthVal::Auto;
                transferred.height = LengthVal::Px(min_h);
                transferred.max_width = LengthVal::None;
                transferred.max_height = LengthVal::None;
                if let Some((w, _)) = intrinsic_replaced_size(ctx, id, &transferred, 0., 0.) {
                    floor = floor.max(w);
                }
            }
            let mut clamped = width.min(cap).max(floor);
            if !ignore_self_width
                && width_applies
                && (style.max_width_intrinsic.is_intrinsic()
                    || style.min_width_intrinsic.is_intrinsic())
            {
                let mut unconstrained = eff_style.clone();
                unconstrained.width = LengthVal::Auto;
                unconstrained.width_intrinsic = IntrinsicSize::None;
                unconstrained.min_width = LengthVal::Auto;
                unconstrained.min_width_intrinsic = IntrinsicSize::None;
                unconstrained.max_width = LengthVal::None;
                unconstrained.max_width_intrinsic = IntrinsicSize::None;
                let intr = intrinsic_replaced_size(ctx, id, &unconstrained, 0., 0.)
                    .map(|(w, _)| w)
                    .unwrap_or(width);
                if style.max_width.resolve(0.).is_none()
                    && style.max_width_intrinsic.is_intrinsic()
                {
                    clamped = clamped.min(intr);
                }
                if style.min_width.resolve(0.).is_none()
                    && style.min_width_intrinsic.is_intrinsic()
                {
                    clamped = clamped.max(intr);
                }
            }
            let result = clamped + edges + margin.horizontal();
            if preferred && !ignore_self_width { ctx.min_cache.insert(id, result); }
            return result;
        }
    }
    let nowrap = matches!(style.white_space, WhiteSpace::Nowrap | WhiteSpace::Pre);
    if style.container_type != ferrum_css::ContainerType::Normal && style.display != Display::Inline
        || nowrap && !matches!(style.display, Display::Block | Display::Inline | Display::InlineBlock | Display::FlowRoot)
        || (preferred && !ignore_self_width && matches!(style.width, LengthVal::Px(_))) {
        return measure_intrinsic_width_inner(ctx, id, is_root, ignore_self_width);
    }
    let (pad, border, margin) = resolve_edges(&style, if nowrap { ctx.viewport_w } else { 0. });
    let horizontal_pb = pad.horizontal() + border.horizontal();
    let edges = horizontal_pb + margin.horizontal();
    if style.writing_mode.is_vertical()
        && !style.display.is_table()
        && !matches!(
            style.display,
            Display::Grid | Display::InlineGrid | Display::Flex | Display::InlineFlex
        )
    {
        let raw_min = measure_vertical_block_width(ctx, id, &style);
        let content = if !ignore_self_width && width_applies {
            apply_intrinsic_min_constraints(ctx, id, &style, horizontal_pb, raw_min)
        } else {
            raw_min
        };
        let value = content + edges;
        if preferred && !ignore_self_width {
            ctx.min_cache.insert(id, value);
        }
        return value;
    }
    if nowrap || matches!(style.display, Display::Grid | Display::InlineGrid) {
        let raw_min = if nowrap {
            measure_unwrapped_flow(ctx, id, &style, true)
        } else {
            ctx.depth += 1;
            let width = measure_grid_intrinsic_width(ctx, id, &style, true);
            ctx.depth -= 1;
            width
        };
        let content = if !ignore_self_width && width_applies {
            apply_intrinsic_min_constraints(ctx, id, &style, horizontal_pb, raw_min)
        } else {
            raw_min
        };
        let value = content + edges;
        if preferred && !ignore_self_width { ctx.min_cache.insert(id, value); }
        return value;
    }
    if style.display.is_table() {
        ctx.depth += 1;
        let raw_min = table::intrinsic_width(ctx, id, &style, true);
        ctx.depth -= 1;
        let content = if !ignore_self_width && width_applies {
            apply_intrinsic_min_constraints(ctx, id, &style, horizontal_pb, raw_min)
        } else {
            raw_min
        };
        let value = content + edges;
        if preferred && !ignore_self_width { ctx.min_cache.insert(id, value); }
        return value;
    }
    let row = matches!(style.display, Display::Flex | Display::InlineFlex)
        && matches!(style.flex_direction, FlexDirection::Row | FlexDirection::RowReverse)
        && style.flex_wrap == FlexWrap::Nowrap;
    let mut width = 0_f32;
    for before in [true, false] {
        if let Some((pseudo, text)) = generated::part(&style, before) {
            width = width.max(min_content_text_width(
                ctx.fonts,
                &apply_text_transform(text, pseudo.text_transform),
                pseudo,
            ));
        }
    }
    let mut row_sum = 0_f32;
    ctx.depth += 1;
    let mut children = Vec::new();
    collect_flow_items(ctx.doc, ctx.styles, id, 0, &mut children);
    for item in children {
        let part = match item {
            FlowItem::Pseudo { owner, before } => {
                if let Some(ost) = ctx.ctx.styles.get(&owner)
                    && let Some((pseudo, text)) = generated::part(ost, before)
                {
                    min_content_text_width(
                        ctx.ctx.fonts,
                        &apply_text_transform(text, pseudo.text_transform),
                        pseudo,
                    )
                } else {
                    continue;
                }
            }
            FlowItem::Node(child) => match &ctx.ctx.doc.nodes[child.0].kind {
                NodeKind::Text(text) => {
                    let owner = text_style_owner(ctx.ctx.doc, ctx.ctx.styles, child, id);
                    let run_style = ctx.ctx.styles.get(&owner).unwrap_or(&style);
                    min_content_text_width(
                        ctx.ctx.fonts,
                        &apply_text_transform(text, run_style.text_transform),
                        run_style,
                    )
                }
                NodeKind::Element(_) => min_content_width(ctx, child),
                _ => continue,
            },
        };
        width = width.max(part);
        if row && part > 0. {
            if row_sum > 0. { row_sum += style.column_gap; }
            row_sum += part;
        }
    }
    ctx.depth -= 1;
    let raw_min = width.max(row_sum);
    let content = if !ignore_self_width && width_applies {
        apply_intrinsic_min_constraints(ctx, id, &style, horizontal_pb, raw_min)
    } else {
        raw_min
    };
    let value = content + edges;
    if preferred && !ignore_self_width { ctx.min_cache.insert(id, value); }
    value
}

fn intrinsic_max_content_box_width(
    ctx: &mut LayoutSession<'_, '_>,
    id: NodeId,
    style: &ComputedStyle,
    ignore_self_width: bool,
) -> f32 {
    let outer = measure_intrinsic_width_inner(ctx, id, true, ignore_self_width);
    let (pad, bdr, mar) = resolve_edges(style, ctx.viewport_w);
    (outer - pad.horizontal() - bdr.horizontal() - mar.horizontal()).max(0.0)
}

fn intrinsic_min_content_box_width(
    ctx: &mut LayoutSession<'_, '_>,
    id: NodeId,
    style: &ComputedStyle,
    ignore_self_width: bool,
) -> f32 {
    let outer = min_content_width_root(ctx, id, ignore_self_width);
    let uses_vp = style.container_type != ferrum_css::ContainerType::Normal
        && style.display != Display::Inline
        || matches!(style.white_space, WhiteSpace::Nowrap | WhiteSpace::Pre)
        || (!ignore_self_width && matches!(style.width, LengthVal::Px(_)));
    let basis = if uses_vp { ctx.viewport_w } else { 0.0 };
    let (pad, bdr, mar) = resolve_edges(style, basis);
    (outer - pad.horizontal() - bdr.horizontal() - mar.horizontal()).max(0.0)
}

#[allow(clippy::too_many_arguments)]
fn resolve_intrinsic_content_width(
    ctx: &mut LayoutSession<'_, '_>,
    id: NodeId,
    style: &ComputedStyle,
    prop_name: &str,
    kind: IntrinsicSize,
    containing_w: f32,
    horizontal_pb: f32,
    avail_content: f32,
    ignore_self_width: bool,
) -> f32 {
    let to_content = |px: f32| {
        if style.box_sizing == BoxSizing::BorderBox {
            (px - horizontal_pb).max(0.0)
        } else {
            px.max(0.0)
        }
    };
    match kind {
        IntrinsicSize::None | IntrinsicSize::Stretch => avail_content.max(0.0),
        IntrinsicSize::StretchFn => style
            .get_sizing_fn(prop_name)
            .and_then(|l| l.resolve(containing_w.max(0.0)))
            .map(to_content)
            .unwrap_or(avail_content.max(0.0)),
        IntrinsicSize::MaxContent | IntrinsicSize::Content => {
            intrinsic_max_content_box_width(ctx, id, style, ignore_self_width)
        }
        IntrinsicSize::MinContent => {
            intrinsic_min_content_box_width(ctx, id, style, ignore_self_width)
        }
        IntrinsicSize::FitContent => {
            let max_c = intrinsic_max_content_box_width(ctx, id, style, ignore_self_width);
            let min_c = intrinsic_min_content_box_width(ctx, id, style, ignore_self_width);
            max_c.min(avail_content.max(0.0).max(min_c))
        }
        IntrinsicSize::FitContentFn => {
            let arg = style
                .get_sizing_fn(prop_name)
                .and_then(|l| l.resolve(containing_w.max(0.0)))
                .map(to_content)
                .unwrap_or(avail_content.max(0.0));
            let max_c = intrinsic_max_content_box_width(ctx, id, style, ignore_self_width);
            let min_c = intrinsic_min_content_box_width(ctx, id, style, ignore_self_width);
            max_c.min(arg.max(min_c))
        }
    }
}

fn layout_block(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    origin_x: f32,
    origin_y: f32,
    containing_w: f32,
    pos_cb: Rect,
) {
    layout_box_internal_in_slot(ctx, ln, origin_x, origin_y, containing_w, containing_w, pos_cb, None);
}

#[allow(clippy::too_many_arguments)]
fn layout_block_in_slot(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    origin_x: f32,
    origin_y: f32,
    containing_w: f32,
    available_w: f32,
    pos_cb: Rect,
) {
    layout_box_internal_in_slot(ctx, ln, origin_x, origin_y, containing_w, available_w, pos_cb, None);
}

fn layout_box_internal(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    origin_x: f32,
    origin_y: f32,
    containing_w: f32,
    pos_cb: Rect,
    shrink_to_fit: Option<f32>,
) {
    layout_box_internal_in_slot(
        ctx,
        ln,
        origin_x,
        origin_y,
        containing_w,
        containing_w,
        pos_cb,
        shrink_to_fit,
    );
}

#[allow(clippy::too_many_arguments)]
fn layout_box_internal_in_slot(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    origin_x: f32,
    origin_y: f32,
    containing_w: f32,
    available_w: f32,
    pos_cb: Rect,
    shrink_to_fit: Option<f32>,
) {
    if ctx.depth >= 256 || ferrum_platform::stack_is_low() {
        return;
    }
    ctx.depth += 1;
    ln.fresh_epoch = ctx.layout_epoch;
    ln.has_inline_relative = false;
    if ln.dom_node==Some(ctx.viewport_overflow) {
        ln.style.overflow_hidden=false;
        ln.style.overflow_y_scrollable=false;
    }
    // Anonymous and generated boxes may carry their own sizes.
    if ln.dom_node.is_none() || ln.pseudo_origin.is_some() {
        resolve_ch_dimensions(ctx.fonts, &mut ln.style);
    }
    layout_normal_flow(ctx, ln, origin_x, origin_y, containing_w, available_w, pos_cb, shrink_to_fit);
    if let Some(dom_id) = ln.dom_node
        && ln.style.display.is_list_item()
    {
        let st = ln.style.clone();
        let ord = ctx.list_ordinal(dom_id);
        attach_list_marker(ctx, ln, &st, pos_cb, ord);
    }
    if let Some(dom_id) = ln.dom_node {
        // Out-of-flow descendants of this box may resolve against a
        // containing block above it; incremental reuse refuses such boxes.
        ln.has_oof = ctx.positioned.contains_key(&dom_id)
            // Positioned ::before/::after attach during the positioned
            // placement walk, not via ctx.positioned here — flag them so
            // their subtree is not wholesale-reused.
            || ln.style.before_block.as_deref().is_some_and(is_out_of_flow)
            || ln.style.after_block.as_deref().is_some_and(is_out_of_flow)
            || ln
                .children
                .iter()
                .any(|c| c.has_oof || is_out_of_flow(&c.style));
        ln.has_float = ln
            .children
            .iter()
            .any(|c| c.has_float || c.style.float != FloatMode::None);
        ln.has_list_item = ln.style.display.is_list_item()
            || ln
                .style
                .before_block
                .as_deref()
                .is_some_and(|b| b.display.is_list_item())
            || ln
                .style
                .after_block
                .as_deref()
                .is_some_and(|a| a.display.is_list_item())
            || ln.children.iter().any(|c| c.has_list_item);
        let inline_relative = |st: &ComputedStyle| {
            st.position == Position::Relative
                && (st.display == Display::Inline || st.display.is_ruby_container())
        };
        let self_inline_relative = inline_relative(&ln.style)
            || ln
                .style
                .before_block
                .as_deref()
                .is_some_and(inline_relative)
            || ln
                .style
                .after_block
                .as_deref()
                .is_some_and(inline_relative);
        ln.has_inline_relative = ln.has_inline_relative
            || self_inline_relative
            || ln.children.iter().any(|c| c.has_inline_relative);
    }
    ctx.depth -= 1;
}

/// Whether the element has direct dimensions relative to a font's zero.
pub fn has_ch_dimensions(s: &ComputedStyle) -> bool {
    [&s.width, &s.min_width, &s.max_width, &s.height, &s.min_height,
        &s.max_height, &s.flex_basis]
        .into_iter().any(|length| matches!(length, LengthVal::Ch { .. }))
}

/// Resolve a private copy for layout or CSSOM. Keep the specified style
/// intact so it can be remeasured when a web font becomes available.
pub fn resolve_ch_dimensions(fonts: &mut FontSystem, style: &mut ComputedStyle) {
    if !has_ch_dimensions(style) { return; }
    let mut metrics = style.clone();
    metrics.letter_spacing = 0.;
    let advance = fonts.measure_style("0", &metrics);
    if !advance.is_finite() || advance <= 0. { return; }
    let s = &mut **style;
    for length in [&mut s.width, &mut s.min_width, &mut s.max_width,
                   &mut s.height, &mut s.min_height, &mut s.max_height, &mut s.flex_basis] {
        if let LengthVal::Ch { count, .. } = *length {
            let px = count * advance;
            if px.is_finite() { *length = LengthVal::Px(px); }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn layout_normal_flow(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    origin_x: f32,
    origin_y: f32,
    containing_w: f32,
    available_w: f32,
    pos_cb: Rect,
    shrink_to_fit: Option<f32>,
) {
    let incoming_typo = ctx.pending_typo.take();
    let (pad, bdr, mut mar) = resolve_edges(&ln.style, containing_w);

    // Check if this is a replaced element (`<img>`, `<canvas>`, `<svg>`, `<input>`, etc.)
    if let Some(dom_id) = ln.dom_node {
        if let Some((rw, rh)) = intrinsic_replaced_size_ex(
            ctx,
            dom_id,
            &ln.style,
            containing_w,
            pos_cb.height,
            shrink_to_fit,
        ) {
            ctx.consumed_first_line = true;
            // Apply horizontal `margin: auto` centering for block-level replaced elements (`svg { display: block; margin: auto; }`)
            if ln.style.display.is_block_outside() && shrink_to_fit.is_none() {
                let total_used = rw + pad.horizontal() + bdr.horizontal();
                let remaining = available_w - total_used;
                if remaining > 0.0 {
                    match (ln.style.margin_left.is_auto(), ln.style.margin_right.is_auto()) {
                        (true, true) => {
                            mar.left = remaining * 0.5;
                            mar.right = remaining * 0.5;
                        }
                        (true, false) => {
                            mar.left = (remaining - mar.right).max(0.0);
                        }
                        (false, true) => {
                            mar.right = (remaining - mar.left).max(0.0);
                        }
                        _ => {}
                    }
                }
            }
            ln.dims.padding = pad;
            ln.dims.border = bdr;
            ln.dims.margin = mar;
            ln.dims.content = Rect {
                x: origin_x + mar.left + bdr.left + pad.left,
                y: origin_y + mar.top + bdr.top + pad.top,
                width: rw,
                height: rh,
            };
            return;
        }
    }

    let allow_auto_margins = shrink_to_fit.is_none();
    let h_pb = pad.horizontal() + bdr.horizontal();
    let avail_content = (available_w - h_pb - mar.horizontal()).max(0.0);
    let intrinsic = IntrinsicWidths {
        width: if shrink_to_fit.is_none()
            && ln.style.width.is_auto()
            && ln.style.width_intrinsic.is_intrinsic()
        {
            ln.dom_node.map(|id| {
                resolve_intrinsic_content_width(
                    ctx,
                    id,
                    &ln.style,
                    "width",
                    ln.style.width_intrinsic,
                    containing_w,
                    h_pb,
                    avail_content,
                    false,
                )
            })
        } else {
            None
        },
        min: if ln.style.min_width.is_auto() && ln.style.min_width_intrinsic.is_intrinsic() {
            ln.dom_node.map(|id| {
                resolve_intrinsic_content_width(
                    ctx,
                    id,
                    &ln.style,
                    "min-width",
                    ln.style.min_width_intrinsic,
                    containing_w,
                    h_pb,
                    avail_content,
                    true,
                )
            })
        } else {
            None
        },
        max: if matches!(ln.style.max_width, LengthVal::None)
            && ln.style.max_width_intrinsic.is_intrinsic()
        {
            ln.dom_node.map(|id| {
                resolve_intrinsic_content_width(
                    ctx,
                    id,
                    &ln.style,
                    "max-width",
                    ln.style.max_width_intrinsic,
                    containing_w,
                    h_pb,
                    avail_content,
                    true,
                )
            })
        } else {
            None
        },
    };
    let content_w = resolve_box_width_in_slot(
        &ln.style,
        containing_w,
        available_w,
        pos_cb.height,
        &pad,
        &bdr,
        &mut mar,
        shrink_to_fit,
        intrinsic,
        allow_auto_margins,
    );
    let (sb_left, sb_top, sb_right, sb_bottom) = ln.style.scrollbar_gutter_insets();
    let scrollbar = EdgeSizes {
        top: sb_top,
        right: sb_right,
        bottom: sb_bottom,
        left: sb_left,
    };
    let content_w = (content_w - scrollbar.horizontal()).max(0.0);
    let content_x = origin_x + mar.left + bdr.left + scrollbar.left + pad.left;
    let content_y = origin_y + mar.top + bdr.top + scrollbar.top + pad.top;

    ln.dims.padding = pad;
    ln.dims.border = bdr;
    ln.dims.margin = mar;
    ln.dims.scrollbar = scrollbar;
    ln.dims.content = Rect {
        x: content_x,
        y: content_y,
        width: content_w,
        height: 0.0,
    };

    let parent_cb_h = pos_cb.height;
    // CSS Box Sizing Level 4: compute definite preferred height from `aspect-ratio` when `height: auto`
    let aspect_content_h = if ln.style.height.is_auto()
        && let Some(ar) = ln.style.aspect_ratio
        && ar > 0.0
        && content_w > 0.0
    {
        let raw_h = if ln.style.box_sizing == BoxSizing::BorderBox {
            let bb_w = content_w + pad.horizontal() + bdr.horizontal();
            ((bb_w / ar) - pad.vertical() - bdr.vertical()).max(0.0)
        } else {
            (content_w / ar).max(0.0)
        };
        Some(apply_explicit_height_constraints(
            &ln.style,
            parent_cb_h,
            &pad,
            &bdr,
            raw_h,
        ))
    } else {
        None
    };

    // Percentage-height children see the used content height, including the
    // min/max constraints that will also apply to the final box.
    let own_definite_h = resolve_height_len(&ln.style.height, parent_cb_h)
        .map(|_| apply_explicit_height_constraints(&ln.style, parent_cb_h, &pad, &bdr, 0.0))
        .or(aspect_content_h)
        .map(|h| if scrollbar.bottom > 0.0 { (h - scrollbar.bottom).max(0.0) } else { h });

    // Percentage heights in normal flow always use the content box.
    // Positioning or transforming the parent does not add its padding to
    // that height. Absolute descendants use the final padding box in
    // layout_positioned, after this pass has finished measuring the flow.
    let child_pos_cb = Rect {
        x: content_x,
        y: content_y,
        width: content_w,
        height: own_definite_h.unwrap_or(0.0),
    };

    // For an absolutely positioned box with auto insets the static position
    // belongs to its spot in normal flow, not the end of the parent.
    // Dispatch formatting context based on `display`
    let auto_h = match ln.style.display {
        Display::Flex | Display::InlineFlex => {
            ctx.consumed_first_line = true;
            layout_flex_children(ctx, ln, child_pos_cb, own_definite_h, parent_cb_h)
        }
        Display::Grid | Display::InlineGrid => {
            ctx.consumed_first_line = true;
            layout_grid_children(ctx, ln, child_pos_cb, own_definite_h)
        }
        Display::Table | Display::InlineTable => {
            ctx.consumed_first_line = true;
            let centered = matches!(ln.style.display, Display::Table)
                && ln.style.float == FloatMode::None
                && !is_out_of_flow(&ln.style)
                && ln
                    .dom_node
                    .and_then(|dom_id| ctx.doc.nodes.get(dom_id.0)?.parent)
                    .and_then(|parent| ctx.styles.get(&parent))
                    .is_some_and(|parent| {
                        parent.text_align == ferrum_css::TextAlign::WebkitCenter
                    });
            layout_table_children(ctx, ln, child_pos_cb, available_w, centered)
        }
        _ => layout_block_and_inline_children(ctx, ln, child_pos_cb, own_definite_h.is_some(), incoming_typo),
    };

    // Size containment computes the principal box as though its contents
    // were empty. Descendants still have boxes and can overflow it.
    let auto_h = if ln.style.container_type == ferrum_css::ContainerType::Size
        && ln.style.display != Display::Inline { 0. } else { auto_h };
    ln.natural_height=Some(auto_h);
    let effective_auto_h = if let Some(ah) = aspect_content_h {
        if ln.style.overflow_hidden {
            ah
        } else {
            ah.max(auto_h)
        }
    } else {
        auto_h
    };
    let definite_height = !ln.style.height.is_auto() || aspect_content_h.is_some();
    let mut used_content_h = apply_explicit_height_constraints(
        &ln.style,
        parent_cb_h,
        &pad,
        &bdr,
        effective_auto_h,
    );
    if definite_height && scrollbar.bottom > 0.0 {
        used_content_h = (used_content_h - scrollbar.bottom).max(0.0);
    }
    ln.dims.content.height = used_content_h;

    // HTML/Blink `<button>` vertically centers its normal-flow contents inside its content box.
    // When single-line content is taller than the explicit button height (e.g. line-height
    // inherited from the page), Blink keeps the content at the top instead of shifting it up.
    if let Some(dom_id) = ln.dom_node
        && matches!(ln.style.display, Display::InlineBlock | Display::Block)
        && ctx.doc.as_element(dom_id).map(|e| e.tag_name.as_str()) == Some("button")
        && auto_h > 0.0
        && ln.dims.content.height > auto_h + 0.5
    {
        let dy = ((ln.dims.content.height - auto_h) * 0.5).max(0.0);
        for c in &mut ln.children {
            c.translate_subtree(0.0, dy);
        }
        for r in &mut ln.text_runs {
            r.rect.y += dy;
            r.baseline_y += dy;
        }
    }

    // Record the normal-flow cursor now. The containing block may still be
    // waiting for other children, flex alignment or an auto height.
    if let Some(dom_id) = ln.dom_node {
        // Plain inline boxes generate text runs rather than layout nodes.
        // Their out-of-flow descendants still participate in positioning.
        // Collect these here, without laying out a second copy of the runs.
        let mut children = ctx.doc.flat_elements(dom_id);
        children.reverse();
        let mut pending = Vec::new();
        while let Some(id)=children.pop() {
            let Some(style)=ctx.ctx.styles.get(&id) else{continue};
            if used_display(ctx.ctx.doc, id, style) == Display::None { continue }
            let has_oof_contents_pseudo = style.display == Display::Contents
                && (style.before_block.as_deref().is_some_and(is_out_of_flow)
                    || style.after_block.as_deref().is_some_and(is_out_of_flow));
            if style.after_positioned.is_some()
                || has_oof_contents_pseudo
                || (style.display != Display::Contents && is_out_of_flow(style))
            {
                let position = ctx.static_positions.remove(&id)
                    .unwrap_or(StaticPosition { x: 0., y: auto_h });
                pending.push((id, position));
            }
            if style.display==Display::Contents ||
               (style.display==Display::Inline && !is_out_of_flow(style) &&
                style.float==FloatMode::None && !is_replaced_or_atomic_inline(ctx,id)){
                children.extend(ctx.doc.flat_elements(id).into_iter().rev());
            }
        }
        if !pending.is_empty() {
            ctx.positioned.insert(dom_id, pending);
        }
    }
}

// Positioned inline ancestors are flattened into line fragments rather than
// represented by LayoutNodes. Their first/last fragments still establish the
// padding box for absolute descendants, including an otherwise empty span.
fn inline_container(
    ctx: &LayoutSession<'_, '_>,
    parent: &LayoutNode,
    child: NodeId,
) -> Option<(NodeId, Rect, f32, f32)> {
    if ctx.inline_containers.is_empty() {
        return None;
    }
    let content = parent.dims.content;
    let mut ancestor = ctx.doc.nodes[child.0].parent;
    let mut containing = None;
    let (mut dx, mut dy) = (0., 0.);
    while let Some(id) = ancestor.filter(|&id| Some(id) != parent.dom_node) {
        let style = ctx.styles.get(&id)?;
        if style.display == Display::Inline {
            if containing.is_none() {
                containing = ctx.inline_containers.get(&id).map(|&r| (id, r));
            }
            let offset = relative_delta(style, content);
            dx += offset.0;
            dy += offset.1;
        } else if style.display != Display::Contents {
            break;
        }
        ancestor = ctx.doc.nodes[id.0].parent;
    }
    containing.map(|(id, mut rect)| {
        rect.x += content.x + dx;
        rect.y += content.y + dy;
        (id, rect, dx, dy)
    })
}

/// Resolve out-of-flow descendants against final padding boxes. Static
/// wrappers do not change the containing block, and a transformed ancestor
/// establishes a separate containing block even for fixed descendants.
fn layout_positioned(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    parent_cb: Rect,
    fixed_cb: Option<Rect>,
) {
    if ctx.depth >= 256 || ferrum_platform::stack_is_low() {
        return;
    }
    ctx.depth += 1;
    place_flow_children(ctx,ln);
    let pos_cb = if ln.style.position != Position::Static || ln.style.establishes_containing_block() {
        ln.dims.padding_box()
    } else {
        parent_cb
    };
    let fixed_cb = if ln.style.establishes_containing_block() { Some(pos_cb) } else { fixed_cb };
    if let Some(pending) = ln.dom_node.and_then(|id| ctx.positioned.remove(&id)) {
        let normal_count=ln.children.len();
        for (child_id, origin) in pending {
            let Some(cst) = ctx.styles.get(&child_id).cloned() else {
                continue;
            };
            if let Some(ref ap) = cst.after_positioned {
                let mut pst = ComputedStyle::default();
                pst.display = Display::Block;
                pst.position = Position::Absolute;
                pst.background_color = ap.background_color;
                pst.color = ap.color;
                pst.font_family = ap.font_family.clone();
                pst.font_size = ap.font_size;
                pst.line_height = ap.line_height;
                let (asc, _) = ctx.fonts.font_vertical_metrics(
                    &pst.font_family,
                    pst.font_size,
                    pst.font_weight,
                    false,
                );
                let tw = ctx.fonts.measure_text(
                    &ap.content,
                    &pst.font_family,
                    pst.font_size,
                    pst.font_weight,
                    false,
                    0.0,
                );
                let px = pos_cb.x + ap.left.unwrap_or(0.0);
                let py = pos_cb.y + ap.top.unwrap_or(0.0);
                let pw = tw.max(pst.font_size);
                let ph = pst.line_height.max(pst.font_size);
                let mut pnode = LayoutNode::new(None, pst.clone());
                pnode.dims.content = Rect {
                    x: px,
                    y: py,
                    width: pw,
                    height: ph,
                };
                let (paint_text, logical_text) =
                    if pst.unicode_bidi.is_override() && pst.direction_rtl {
                        let vis = reverse_rtl_override_clusters(&ap.content);
                        let log = (vis != ap.content).then(|| ap.content.clone());
                        (vis, log)
                    } else {
                        (ap.content.clone(), None)
                    };
                pnode.text_runs.push(TextRun {
                    text_node: child_id,
                    style_node: child_id,
                    style: pst,
                    rect: Rect {
                        x: px,
                        y: py,
                        width: pw,
                        height: ph,
                    },
                    baseline_y: py + asc.min(ph),
                    text: paint_text,
                    logical_text,
                    inline_bg: None,
                    space_before: false,
                    has_typographic_pseudo: false,
                    vertical: false,
                    vertical_rotated: false,
                    vertical_ccw: false,
                });
                ln.children.push(pnode);
            }
            if cst.display == Display::Contents {
                place_oof_pseudo_blocks(ctx, ln, Some(child_id), &cst, pos_cb, fixed_cb, origin, false);
            }
            if matches!(cst.display, Display::None | Display::Contents) || !is_out_of_flow(&cst) {
                continue;
            }
            let (cb, origin) = if cst.position == Position::Absolute
                && let Some((owner, cb, dx, dy)) = inline_container(ctx, ln, child_id)
            {
                if cst.height.is_auto() && !cst.top.is_auto() && !cst.bottom.is_auto()
                    && ctx.doc.nodes[child_id.0].first_child.is_none()
                    && ctx.fragment_count < 32768
                    && let Some(pieces) = ctx.inline_pieces.get(&owner).cloned()
                {
                    // An empty stretched decoration covers exactly the
                    // fragments of its containing inline, never the gutter.
                    ctx.fragment_count += pieces.len();
                    for mut piece in pieces {
                        piece.x += ln.dims.content.x + dx;
                        piece.y += ln.dims.content.y + dy;
                        let item = place_absolute(ctx, ln, Some(child_id), &cst, piece, fixed_cb, origin);
                        ln.children.push(item);
                    }
                    continue;
                }
                (cb, StaticPosition { x: origin.x + dx, y: origin.y + dy })
            } else {
                (pos_cb, origin)
            };
            let abs_node=place_absolute(ctx,ln,Some(child_id),&cst,cb,fixed_cb,origin);
            ln.children.push(abs_node);
        }
        if normal_count>0 && ln.children.len()>normal_count {
            restore_positioned_order(ctx, ln);
        }
    }
    // Generated boxes participate in positioning and stacking, but never
    // consume a line or move the contents of a button/scroll container.
    let self_style = ln.style.clone();
    place_oof_pseudo_blocks(
        ctx,
        ln,
        ln.dom_node,
        &self_style,
        pos_cb,
        fixed_cb,
        StaticPosition::default(),
        true,
    );

    for child in &mut ln.children {
        layout_positioned(ctx, child, pos_cb, fixed_cb);
    }
    ctx.depth -= 1;
}

#[allow(clippy::too_many_arguments)]
fn place_oof_pseudo_blocks(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    owner: Option<NodeId>,
    host_style: &ComputedStyle,
    pos_cb: Rect,
    fixed_cb: Option<Rect>,
    origin: StaticPosition,
    insert_before_at_front: bool,
) {
    for before in [true, false] {
        let pseudo = if before {
            host_style.before_block.as_deref()
        } else {
            host_style.after_block.as_deref()
        };
        if let Some(style) = pseudo.filter(|s| is_out_of_flow(s)) {
            let pseudo_text = if before {
                host_style.before_content.as_deref()
            } else if host_style.after_positioned.is_none() {
                host_style.after_content.as_deref()
            } else {
                None
            };
            // A generated box has no DOM children for intrinsic sizing.
            // Measure its text before resolving right/bottom insets, otherwise
            // the glyph starts at the right edge of a zero-width rectangle.
            let text = pseudo_text.filter(|v| !v.is_empty());
            let mut sized;
            let box_style = if let Some(text) = text {
                sized = style.clone();
                let (pad, border, _) = resolve_edges(style, pos_cb.width);
                let include_edges = style.box_sizing == BoxSizing::BorderBox;
                if style.width.is_auto() && (style.left.is_auto() || style.right.is_auto()) {
                    let edges = if include_edges {
                        pad.horizontal() + border.horizontal()
                    } else {
                        0.
                    };
                    sized.width = LengthVal::Px(ctx.fonts.measure_style(text, style) + edges);
                }
                if style.height.is_auto() && (style.top.is_auto() || style.bottom.is_auto()) {
                    let edges = if include_edges {
                        pad.vertical() + border.vertical()
                    } else {
                        0.
                    };
                    sized.height = LengthVal::Px(style.line_height + edges);
                }
                &sized
            } else {
                style
            };
            let mut generated = place_absolute(ctx, ln, None, box_style, pos_cb, fixed_cb, origin);
            generated.pseudo_origin = owner.map(|id| {
                if before {
                    PseudoOrigin::Before(id)
                } else {
                    PseudoOrigin::After(id)
                }
            });
            if let (Some(owner), Some(text)) = (owner, text) {
                let baseline = Strut::new(ctx.fonts, style).baseline;
                let rect = generated.dims.content;
                let (paint_text, logical_text) =
                    if style.unicode_bidi.is_override() && style.direction_rtl {
                        let vis = reverse_rtl_override_clusters(text);
                        let log = (vis != text).then(|| text.to_owned());
                        (vis, log)
                    } else {
                        (text.to_owned(), None)
                    };
                generated.text_runs.push(TextRun {
                    text_node: owner,
                    style_node: owner,
                    style: style.clone(),
                    rect,
                    baseline_y: rect.y + baseline,
                    text: paint_text,
                    logical_text,
                    inline_bg: None,
                    space_before: false,
                    has_typographic_pseudo: false,
                    vertical: false,
                    vertical_rotated: false,
                    vertical_ccw: false,
                });
            }
            if style.display.is_list_item() {
                let ord = owner.map_or(1, |id| ctx.pseudo_list_ordinal(id, before));
                attach_list_marker(ctx, &mut generated, style, pos_cb, ord);
            }
            if before && insert_before_at_front {
                ln.children.insert(0, generated);
            } else {
                ln.children.push(generated);
            }
        }
    }
}

/// Positions are resolved after the normal flow has acquired its final
/// dimensions, but a delayed layout pass must not raise the boxes above
/// later positioned siblings. CSS 2.2 Appendix E uses tree order for equal
/// stacking levels. NodeId is allocation order, so build ranks from the
/// current flattened tree, including slotted and display:contents nodes.
fn restore_positioned_order(ctx: &LayoutSession<'_, '_>, parent: &mut LayoutNode) {
    let Some(owner)=parent.dom_node else{return};
    let items = matches!(
        parent.style.display,
        Display::Flex | Display::InlineFlex | Display::Grid | Display::InlineGrid
    );
    let mut ranks=HashMap::with_capacity(parent.children.len());
    let mut stack=ctx.doc.flat_children(owner);
    stack.reverse();
    while let Some(id)=stack.pop() {
        ranks.insert(id,ranks.len()+1);
        let Some(s)=ctx.styles.get(&id) else {continue};
        if s.display==Display::Contents ||
           (s.display==Display::Inline && !is_out_of_flow(s) &&
            s.float==FloatMode::None && !is_replaced_or_atomic_inline(ctx,id)) {
            stack.extend(ctx.doc.flat_children(id).into_iter().rev());
        }
    }
    // Absolute children are treated as order:0 for painting amongst
    // flex/grid items, regardless of their specified order.
    parent.children.sort_by_cached_key(|child|{
        let id=child.dom_node.or_else(||child.text_runs.first().map(|run|run.text_node));
        let order=if items && !is_out_of_flow(&child.style) {child.style.order} else {0};
        (order,id.and_then(|id|ranks.get(&id).copied()).unwrap_or(0))
    });
}

fn place_absolute(
    ctx:&mut LayoutSession<'_, '_>,
    ln:&LayoutNode,
    child_id:Option<NodeId>,
    cst:&ComputedStyle,
    pos_cb:Rect,
    fixed_cb:Option<Rect>,
    origin: StaticPosition,
) -> LayoutNode {
    let content_x = ln.dims.content.x;
    let content_y = ln.dims.content.y;
    let is_modal = child_id.is_some_and(|id| ctx.doc.is_modal_dialog(id));
    let has_transform = fixed_cb.is_some() && !is_modal;
    let cb = if cst.position == Position::Fixed || is_modal {
        if is_modal {
            Rect {
                x: 0.0,
                y: 0.0,
                width: ctx.viewport_w,
                height: ctx.viewport_h,
            }
        } else {
            fixed_cb.unwrap_or(Rect {
                x: 0.0,
                y: 0.0,
                width: ctx.viewport_w,
                height: ctx.viewport_h,
            })
        }
    } else {
        pos_cb
    };
    let left_opt = cst.left.resolve(cb.width);
    let right_opt = cst.right.resolve(cb.width);
    let top_opt = cst.top.resolve(cb.height);
    let bottom_opt = cst.bottom.resolve(cb.height);
    let both_x = left_opt.is_some() && right_opt.is_some();
    let is_replaced = child_id
        .and_then(|id| intrinsic_replaced_size(ctx, id, cst, cb.width, cb.height))
        .is_some();
    let fit = if cst.width.is_auto() && !both_x && !cst.width_intrinsic.is_intrinsic() {
        Some(child_id.map_or(0., |id| measure_intrinsic_width(ctx, id)))
    } else {
        None
    };
    let avail_w = if let (Some(l), Some(r)) = (left_opt, right_opt)
        && cst.width.is_auto()
        && !is_replaced
    {
        (cb.width - l - r).max(0.0)
    } else {
        cb.width
    };

    let mut abs_style = cst.clone();
    // Auto margins on out-of-flow elements are resolved against the inset-reduced
    // rectangle below, not against `cb.width` inside `resolve_box_width`.
    if abs_style.margin_left.is_auto() {
        abs_style.margin_left = LengthVal::zero();
    }
    if abs_style.margin_right.is_auto() {
        abs_style.margin_right = LengthVal::zero();
    }
    // Blink stretches abspos form controls (input/button/select/textarea) between
    // `top` and `bottom` even though they are replaced elements for intrinsic sizing.
    let stretchable_form_control = child_id
        .and_then(|id| ctx.doc.as_element(id))
        .is_some_and(|el| matches!(el.tag_name.as_str(), "input" | "button" | "select" | "textarea"));
    // CSS2.1 §10.6.4: non-replaced abspos/fixed element with `height: auto` (and not
    // `height: fit-content`) and both `top` and `bottom` specified stretches between them.
    let stretched_inset_h = if cst.height.is_auto()
        && !cst.height_intrinsic.is_intrinsic()
        && (!is_replaced || stretchable_form_control)
        && let (Some(t), Some(b)) = (top_opt, bottom_opt)
    {
        let (apad, abdr, amar) = resolve_edges(cst, cb.width);
        let avail_h = (cb.height - t - b - amar.vertical()).max(0.0);
        Some(if cst.box_sizing == BoxSizing::BorderBox {
            avail_h
        } else {
            (avail_h - apad.vertical() - abdr.vertical()).max(0.0)
        })
    } else {
        None
    };
    if let Some(h_val) = stretched_inset_h {
        abs_style.height = LengthVal::Px(h_val);
    }

    let mut abs_node = LayoutNode::new(child_id, abs_style);
    if is_modal {
        abs_node.is_fixed = true;
    } else if cst.position == Position::Fixed && has_transform {
        abs_node.is_fixed = false;
    }
    layout_box_internal(ctx, &mut abs_node, cb.x, cb.y, avail_w, cb, fit);
    abs_node.style.height = cst.height.clone();
    abs_node.style.margin_left = cst.margin_left.clone();
    abs_node.style.margin_right = cst.margin_right.clone();
    let bb = abs_node.dims.border_box();
    let is_flex_parent = matches!(ln.style.display, Display::Flex | Display::InlineFlex);
    let is_flex_row = matches!(
        ln.style.flex_direction,
        FlexDirection::Row | FlexDirection::RowReverse
    );
    let target_x = if let (Some(l), Some(r)) = (left_opt, right_opt) {
        let free_x = cb.width - l - r - bb.width;
        match (cst.margin_left.is_auto(), cst.margin_right.is_auto()) {
            (true, true) => {
                let ml = (free_x * 0.5).max(0.0);
                abs_node.dims.margin.left = ml;
                abs_node.dims.margin.right = (free_x - ml).max(0.0);
                cb.x + l + ml
            }
            (true, false) => {
                let ml = (free_x - abs_node.dims.margin.right).max(0.0);
                abs_node.dims.margin.left = ml;
                cb.x + l + ml
            }
            (false, true) => {
                let ml = abs_node.dims.margin.left;
                abs_node.dims.margin.right = (free_x - ml).max(0.0);
                cb.x + l + ml
            }
            (false, false) => cb.x + l + abs_node.dims.margin.left,
        }
    } else if let Some(l) = left_opt {
        cb.x + l + abs_node.dims.margin.left
    } else if let Some(r) = right_opt {
        cb.x + cb.width - r - bb.width - abs_node.dims.margin.right
    } else if is_flex_parent {
        // CSS Flexbox §4.1: static position of abspos child inside a flex container
        // Center/end alignment can place an oversized child before the
        // content edge, including inside a zero-sized flex wrapper.
        let free_x = ln.dims.content.width - abs_node.dims.margin_box().width;
        let off_x = if is_flex_row {
            match ln.style.justify_content {
                JustifyContent::Center => free_x * 0.5,
                JustifyContent::FlexEnd => free_x,
                _ => 0.0,
            }
        } else {
            match cst.align_self.unwrap_or(ln.style.align_items) {
                AlignItems::Center => free_x * 0.5,
                AlignItems::FlexEnd => free_x,
                _ => 0.0,
            }
        };
        content_x + off_x + abs_node.dims.margin.left
    } else if ln.style.writing_mode.block_rtl() {
        content_x + origin.x - bb.width - abs_node.dims.margin.right
    } else {
        content_x + origin.x + abs_node.dims.margin.left
    };
    let target_y = if let (Some(t), Some(b)) = (top_opt, bottom_opt) {
        let free_y = cb.height - t - b - bb.height;
        match (cst.margin_top.is_auto(), cst.margin_bottom.is_auto()) {
            (true, true) => {
                let mt = (free_y * 0.5).max(0.0);
                abs_node.dims.margin.top = mt;
                abs_node.dims.margin.bottom = (free_y - mt).max(0.0);
                cb.y + t + mt
            }
            (true, false) => {
                let mt = (free_y - abs_node.dims.margin.bottom).max(0.0);
                abs_node.dims.margin.top = mt;
                cb.y + t + mt
            }
            (false, true) => {
                let mt = abs_node.dims.margin.top;
                abs_node.dims.margin.bottom = (free_y - mt).max(0.0);
                cb.y + t + mt
            }
            (false, false) => cb.y + t + abs_node.dims.margin.top,
        }
    } else if let Some(t) = top_opt {
        cb.y + t + abs_node.dims.margin.top
    } else if let Some(b) = bottom_opt {
        cb.y + cb.height - b - bb.height - abs_node.dims.margin.bottom
    } else if is_flex_parent {
        // CSS Flexbox §4.1: static position of abspos child inside a flex container
        let free_y = ln.dims.content.height - abs_node.dims.margin_box().height;
        let off_y = if is_flex_row {
            match cst.align_self.unwrap_or(ln.style.align_items) {
                AlignItems::Center => free_y * 0.5,
                AlignItems::FlexEnd => free_y,
                _ => 0.0,
            }
        } else {
            match ln.style.justify_content {
                JustifyContent::Center => free_y * 0.5,
                JustifyContent::FlexEnd => free_y,
                _ => 0.0,
            }
        };
        content_y + off_y + abs_node.dims.margin.top
    } else if ln.style.writing_mode.is_vertical()
        && (ln.style.direction_rtl
            ^ matches!(ln.style.writing_mode, ferrum_css::WritingMode::SidewaysLr))
    {
        content_y + ln.dims.content.height - origin.y - bb.height - abs_node.dims.margin.bottom
    } else {
        content_y + origin.y + abs_node.dims.margin.top
    };
    let cur_bb = abs_node.dims.border_box();
    abs_node.translate_subtree(target_x - cur_bb.x, target_y - cur_bb.y);
    apply_transform_offset(&mut abs_node);
    abs_node
}

fn apply_transform_offset(ln: &mut LayoutNode) {
    let bb = ln.dims.border_box();
    let transform = ln.style.transforms.resolve(bb.width, bb.height);
    let (tx, ty) = (transform.e, transform.f);
    // Adaptive: incremental passes visit reused boxes whose previous
    // translate is already baked in, so apply only the difference. Fresh
    // boxes carry `applied_transform = (0, 0)` and behave exactly as before.
    let dx = tx - ln.applied_transform.0;
    let dy = ty - ln.applied_transform.1;
    if dx.abs() > 0.01 || dy.abs() > 0.01 {
        ln.translate_subtree(dx, dy);
    }
    ln.applied_transform = (tx, ty);
}

// CSS Position 3 §3.3 and CSS Transforms §3. In-flow offsets must be
// applied *after* the formatting context places every item. Earlier offsets
// were cancelled by flex cross-axis alignment and inline baseline placement.
// Resolve positioned descendants after these moves so fixed viewport boxes
// remain stationary while absolute boxes follow their containing blocks.
fn relative_delta(style:&ComputedStyle, flow:Rect)->(f32,f32){
    if style.position!=Position::Relative{return (0.,0.)}
    let x=style.left.resolve(flow.width)
        .unwrap_or_else(||-style.right.resolve_or(flow.width,0.));
    let y=style.top.resolve(flow.height)
        .unwrap_or_else(||-style.bottom.resolve_or(flow.height,0.));
    (x,y)
}
fn place_visual_box(node:&mut LayoutNode, flow:Rect, inherited:(f32,f32)){
    let (x,y)=relative_delta(&node.style,flow);
    let target=(x+inherited.0,y+inherited.1);
    // Adaptive: reused boxes already carry the offset from their previous
    // pass; apply only the difference so repeated placement walks stay
    // idempotent. Fresh boxes start at (0, 0) and translate by the full
    // offset exactly like the non-adaptive version.
    let dx=target.0-node.applied_offset.0;
    let dy=target.1-node.applied_offset.1;
    node.translate_subtree(dx,dy);
    node.applied_offset=target;
    apply_transform_offset(node);
}

fn place_flow_children(ctx:&LayoutSession<'_,'_>,parent:&mut LayoutNode) {
    let container=parent.dims.content;
    let parent_id=parent.dom_node;
    // Plain inline elements are flattened into word runs. Accumulate the
    // relative offsets of inline ancestors without moving neighbouring words.
    let inline_delta=|mut current:Option<NodeId>|{
        let (mut x,mut y)=(0.,0.);
        if parent_id.is_some() && ctx.inline_insets {
            for _ in 0..256 {
                if current==parent_id{break}
                let Some(id)=current else{break};
                let Some(style)=ctx.styles.get(&id) else{break};
                if style.display==Display::Inline {
                    let (dx,dy)=relative_delta(style,container);
                    x+=dx;
                    y+=dy;
                }else if style.display!=Display::Contents{break}
                current=ctx.doc.nodes[id.0].parent;
            }
        }
        (x,y)
    };
    if ctx.inline_insets{
        let mut cached=None;
        let mut offset=(0.,0.);
        for run in &mut parent.text_runs {
            if Some(run.style_node)!=cached {
                cached=Some(run.style_node);
                offset=inline_delta(cached);
            }
            run.rect.x+=offset.0;
            run.rect.y+=offset.1;
            run.baseline_y+=offset.1;
        }
    }
    for child in &mut parent.children {
        if let Some(id)=child.dom_node && !is_out_of_flow(&child.style) {
            let inherited=inline_delta(ctx.doc.nodes[id.0].parent);
            place_visual_box(child,container,inherited);
        } else if child.pseudo_origin.is_some() && !is_out_of_flow(&child.style) {
            place_visual_box(child, container, (0., 0.));
        }
    }
}

/// Floats nested inside an inline box (e.g. `<a><img style="float:right"></a>`)
/// are hoisted into the nearest block formatting context: they participate in
/// line wrapping and are laid out as ordinary child floats of that block.
fn collect_nested_floats(
    ctx: &LayoutSession<'_, '_>,
    node_id: NodeId,
    out: &mut Vec<NodeId>,
) {
    let Some(st) = ctx.styles.get(&node_id) else {
        return;
    };
    if st.display == Display::None || is_out_of_flow(st) {
        return;
    }
    if st.float != FloatMode::None {
        out.push(node_id);
        return;
    }
    if !matches!(st.display, Display::Inline | Display::Contents)
        || is_replaced_or_atomic_inline(ctx, node_id)
    {
        return;
    }
    for cid in ctx.doc.flat_children(node_id) {
        if matches!(ctx.doc.nodes[cid.0].kind, NodeKind::Element(_)) {
            collect_nested_floats(ctx, cid, out);
        }
    }
}

fn first_text_baseline(node: &LayoutNode) -> Option<f32> {
    if let Some(run) = node.text_runs.first() {
        return Some(run.baseline_y);
    }
    for child in &node.children {
        if !is_out_of_flow(&child.style)
            && child.style.float == FloatMode::None
            && let Some(y) = first_text_baseline(child)
        {
            return Some(y);
        }
    }
    None
}

fn attach_list_marker(
    ctx: &mut LayoutSession<'_, '_>,
    box_node: &mut LayoutNode,
    cst: &ComputedStyle,
    pos_cb: Rect,
    li_ordinal: usize,
) {
    if !cst.display.is_list_item() || cst.list_style_type == ListStyleType::None {
        return;
    }
    // An outside list marker still establishes the first line of
    // an otherwise empty item. Consecutive bullets cannot overlap.
    if box_node.dims.content.height == 0.
        && cst.height.is_auto()
        && box_node.children.is_empty()
        && box_node.text_runs.is_empty()
        && box_node.natural_height.is_some()
        && cst.container_type != ferrum_css::ContainerType::Size
    {
        box_node.dims.content.height = apply_explicit_height_constraints(
            cst,
            pos_cb.height,
            &box_node.dims.padding,
            &box_node.dims.border,
            cst.line_height,
        );
        box_node.self_collapsing = false;
    }
    let ord = li_ordinal.max(1);
    let marker_str = match cst.list_style_type {
        ListStyleType::Disc => String::from("•"),
        ListStyleType::Circle => String::from("◦"),
        ListStyleType::Square => String::from("▪"),
        ListStyleType::Decimal => format!("{ord}."),
        ListStyleType::None => String::new(),
    };
    let (asc, _) = ctx.fonts.font_vertical_metrics(
        &cst.font_family,
        cst.font_size,
        cst.font_weight,
        false,
    );
    let mw = ctx.fonts.measure_text(
        &marker_str,
        &cst.font_family,
        cst.font_size,
        cst.font_weight,
        false,
        0.0,
    );
    let baseline_y = first_text_baseline(box_node).unwrap_or(box_node.dims.content.y + asc);
    box_node.list_marker = Some((
        box_node.dims.border_box().x - mw - 7.0,
        baseline_y,
        marker_str,
    ));
}

#[allow(clippy::too_many_arguments)]
fn place_float_box(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    child_id: NodeId,
    cst: &ComputedStyle,
    cx: f32,
    cy: f32,
    cw: f32,
    pos_cb: Rect,
    cursor_y: &mut f32,
    left_float_bottom: &mut f32,
    right_float_bottom: &mut f32,
    left_float_x: &mut f32,
    right_float_x: &mut f32,
) {
    if cst.clear != ClearMode::None {
        let target = match cst.clear {
            ClearMode::Left => *left_float_bottom,
            ClearMode::Right => *right_float_bottom,
            ClearMode::Both => left_float_bottom.max(*right_float_bottom),
            ClearMode::None => 0.0,
        };
        if target > *cursor_y {
            *cursor_y = target;
        }
    }
    if *cursor_y >= *left_float_bottom {
        *left_float_x = 0.0;
    }
    if *cursor_y >= *right_float_bottom {
        *right_float_x = cw;
    }
    let fit_w = if cst.width.is_auto() && cst.width_intrinsic.is_intrinsic() {
        None
    } else {
        let preferred = measure_intrinsic_width(ctx, child_id);
        let w = if cst.width.is_auto() && preferred > cw {
            // CSS 2.2 §10.3.5: a float can overflow a narrower containing
            // block, including a zero-width one, down to its min-content size.
            preferred.min(cw.max(min_content_width(ctx, child_id)))
        } else {
            preferred.min(cw)
        };
        Some(w)
    };
    let mut fbox = LayoutNode::new(Some(child_id), cst.clone());
    layout_box_internal(ctx, &mut fbox, cx, cy + *cursor_y, cw, pos_cb, fit_w);
    let mb = fbox.dims.margin_box();
    if cst.float == FloatMode::Left {
        while *left_float_x + mb.width > *right_float_x
            && (*left_float_x > 0.0 || *right_float_x < cw)
        {
            let next_y = match (*left_float_x > 0.0, *right_float_x < cw) {
                (true, true) => (*left_float_bottom).min(*right_float_bottom),
                (true, false) => *left_float_bottom,
                (false, true) => *right_float_bottom,
                (false, false) => break,
            };
            if !(next_y > *cursor_y) {
                break;
            }
            *cursor_y = next_y;
            if *cursor_y >= *left_float_bottom {
                *left_float_x = 0.0;
            }
            if *cursor_y >= *right_float_bottom {
                *right_float_x = cw;
            }
        }
        let dx = (cx + *left_float_x) - mb.x;
        let dy = (cy + *cursor_y) - mb.y;
        fbox.translate_subtree(dx, dy);
        *left_float_x += mb.width;
        *left_float_bottom = (*left_float_bottom).max(*cursor_y + mb.height);
    } else {
        while *right_float_x - mb.width < *left_float_x
            && (*right_float_x < cw || *left_float_x > 0.0)
        {
            let next_y = match (*right_float_x < cw, *left_float_x > 0.0) {
                (true, true) => (*right_float_bottom).min(*left_float_bottom),
                (true, false) => *right_float_bottom,
                (false, true) => *left_float_bottom,
                (false, false) => break,
            };
            if !(next_y > *cursor_y) {
                break;
            }
            *cursor_y = next_y;
            if *cursor_y >= *left_float_bottom {
                *left_float_x = 0.0;
            }
            if *cursor_y >= *right_float_bottom {
                *right_float_x = cw;
            }
        }
        *right_float_x -= mb.width;
        let dx = (cx + *right_float_x) - mb.x;
        let dy = (cy + *cursor_y) - mb.y;
        fbox.translate_subtree(dx, dy);
        *right_float_bottom = (*right_float_bottom).max(*cursor_y + mb.height);
    }
    ln.children.push(fbox);
}

#[allow(clippy::too_many_arguments)]
fn place_float_pseudo_box(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    owner: NodeId,
    before: bool,
    p_st: &ComputedStyle,
    content: &str,
    cx: f32,
    cy: f32,
    cw: f32,
    pos_cb: Rect,
    cursor_y: &mut f32,
    left_float_bottom: &mut f32,
    right_float_bottom: &mut f32,
    left_float_x: &mut f32,
    right_float_x: &mut f32,
) {
    let fit_w = if content.is_empty() {
        0.0
    } else {
        let text = apply_text_transform(content, p_st.text_transform);
        ctx.fonts.measure_style(&text, p_st).min(cw)
    };
    let mut pbox = generated::layout_block_pseudo(
        ctx,
        owner,
        Some(before),
        p_st,
        content,
        cx,
        cy + *cursor_y,
        cw,
        pos_cb,
        Some(fit_w),
    );
    let mb = pbox.dims.margin_box();
    if p_st.float == FloatMode::Left {
        while *left_float_x + mb.width > *right_float_x
            && (*left_float_x > 0.0 || *right_float_x < cw)
        {
            let next_y = match (*left_float_x > 0.0, *right_float_x < cw) {
                (true, true) => (*left_float_bottom).min(*right_float_bottom),
                (true, false) => *left_float_bottom,
                (false, true) => *right_float_bottom,
                (false, false) => break,
            };
            if !(next_y > *cursor_y) {
                break;
            }
            *cursor_y = next_y;
            if *cursor_y >= *left_float_bottom {
                *left_float_x = 0.0;
            }
            if *cursor_y >= *right_float_bottom {
                *right_float_x = cw;
            }
        }
        let dx = (cx + *left_float_x) - mb.x;
        let dy = (cy + *cursor_y) - mb.y;
        pbox.translate_subtree(dx, dy);
        *left_float_x += mb.width;
        *left_float_bottom = (*left_float_bottom).max(*cursor_y + mb.height);
    } else {
        while *right_float_x - mb.width < *left_float_x
            && (*right_float_x < cw || *left_float_x > 0.0)
        {
            let next_y = match (*right_float_x < cw, *left_float_x > 0.0) {
                (true, true) => (*right_float_bottom).min(*left_float_bottom),
                (true, false) => *right_float_bottom,
                (false, true) => *left_float_bottom,
                (false, false) => break,
            };
            if !(next_y > *cursor_y) {
                break;
            }
            *cursor_y = next_y;
            if *cursor_y >= *left_float_bottom {
                *left_float_x = 0.0;
            }
            if *cursor_y >= *right_float_bottom {
                *right_float_x = cw;
            }
        }
        *right_float_x -= mb.width;
        let dx = (cx + *right_float_x) - mb.x;
        let dy = (cy + *cursor_y) - mb.y;
        pbox.translate_subtree(dx, dy);
        *right_float_bottom = (*right_float_bottom).max(*cursor_y + mb.height);
    }
    ln.children.push(pbox);
}

/// CSS 2.1 §8.3.1: a set of adjoining margins collapses to the largest
/// positive margin plus the smallest (most negative) negative margin.
fn collapse_margin_set(values: impl IntoIterator<Item = f32>) -> f32 {
    let mut max_pos = 0.0f32;
    let mut min_neg = 0.0f32;
    for v in values {
        if v > max_pos {
            max_pos = v;
        }
        if v < min_neg {
            min_neg = v;
        }
    }
    max_pos + min_neg
}

/// Adjoining vertical margins reduced to their largest positive and smallest
/// negative components. Keeping both lets margin sets collapse associatively
/// (CSS 2.1 §8.3.1).
#[derive(Clone, Copy, Default)]
struct MarginSet {
    pos: f32,
    neg: f32,
}

impl MarginSet {
    fn from_margin(v: f32) -> Self {
        if v > 0.0 {
            Self { pos: v, neg: 0.0 }
        } else {
            Self { pos: 0.0, neg: v }
        }
    }

    fn adjoin(self, other: Self) -> Self {
        Self {
            pos: self.pos.max(other.pos),
            neg: self.neg.min(other.neg),
        }
    }

    fn value(self) -> f32 {
        self.pos + self.neg
    }
}

/// Effective top margin of a normal-flow block-level box as seen by its
/// parent: its own top margin collapsed with the top margins of its first
/// in-flow block-level descendants through boxes that have no top border or
/// padding and do not establish a new block formatting context
/// (CSS 2.1 §8.3.1).
fn effective_top_margin_set(
    ctx: &LayoutSession<'_, '_>,
    id: NodeId,
    style: &ComputedStyle,
    containing_w: f32,
) -> MarginSet {
    effective_top_margin_set_depth(ctx, id, style, containing_w, 0)
}

fn effective_top_margin_set_depth(
    ctx: &LayoutSession<'_, '_>,
    id: NodeId,
    style: &ComputedStyle,
    containing_w: f32,
    depth: usize,
) -> MarginSet {
    let (pad, border, margin) = resolve_edges(style, containing_w);
    let set = MarginSet::from_margin(margin.top);
    if depth >= 64
        || style.float != FloatMode::None
        || is_out_of_flow(style)
        || style.overflow_hidden
        || style.display.establishes_bfc()
        || !matches!(style.display, Display::Block | Display::ListItem)
        || border.top != 0.0
        || pad.top != 0.0
    {
        return set;
    }
    // A non-floated block `::before` precedes the in-flow children and breaks
    // the sibling chain with their top margins.
    if style.before_block.as_deref().is_some_and(|b| {
        !is_out_of_flow(b)
            && generated::block(b)
            && b.display != Display::None
            && b.float == FloatMode::None
    }) {
        return set;
    }
    let mut raw_kids = Vec::new();
    collect_flow_items_ex(ctx.doc, ctx.styles, id, 0, false, &mut raw_kids);
    for item in raw_kids {
        let child_id = match item {
            FlowItem::Pseudo { .. } => return set,
            FlowItem::Node(cid) => cid,
        };
        if let NodeKind::Text(t) = &ctx.doc.nodes[child_id.0].kind {
            if t.chars().all(is_css_collapsible_ws) {
                continue;
            }
            return set;
        }
        let Some(child_style) = ctx.styles.get(&child_id) else {
            continue;
        };
        let used_disp = used_display(ctx.doc, child_id, child_style);
        if used_disp == Display::None {
            continue;
        }
        if used_disp.is_inline_outside()
            || is_inline_level_child(ctx.doc, ctx.styles, child_id)
        {
            return set;
        }
        if is_out_of_flow(child_style) || child_style.float != FloatMode::None {
            continue;
        }
        if table::is_table_internal_child(ctx.doc, ctx.styles, child_id) {
            return set;
        }
        if child_style.clear != ClearMode::None {
            // Clearance prevents the child's top margin from adjoining the parent's.
            return set;
        }
        if !used_disp.is_block_outside() {
            return set;
        }
        let (cpad, cbdr, cmar) = resolve_edges(child_style, containing_w);
        let hpb = cpad.horizontal() + cbdr.horizontal();
        let child_w = match child_style.width.resolve(containing_w) {
            Some(w) if child_style.box_sizing == BoxSizing::BorderBox => (w - hpb).max(0.0),
            Some(w) => w.max(0.0),
            None => (containing_w - hpb - cmar.horizontal()).max(0.0),
        };
        let child_set = effective_top_margin_set_depth(
            ctx,
            child_id,
            child_style,
            child_w,
            depth + 1,
        );
        return set.adjoin(child_set);
    }
    set
}

/// Floats inside non-BFC descendants participate in the nearest enclosing
/// block formatting context. Collect them recursively, stopping at boxes
/// that establish their own independent formatting context.
fn collect_escaped_floats(node: &LayoutNode, out: &mut Vec<(FloatMode, Rect)>) {
    for c in &node.children {
        if c.style.float != FloatMode::None {
            out.push((c.style.float, c.dims.margin_box()));
            continue;
        }
        if is_out_of_flow(&c.style)
            || c.bfc_item
            || c.style.overflow_hidden
            || c.style.display.establishes_bfc()
        {
            continue;
        }
        collect_escaped_floats(c, out);
    }
}

fn layout_block_and_inline_children(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    pos_cb: Rect,
    cb_height_definite: bool,
    incoming_typo: Option<TypoPropagation>,
) -> f32 {
    if ln.style.writing_mode.is_vertical() {
        return vertical::layout_vertical_block_children(ctx, ln, pos_cb, cb_height_definite);
    }
    let Some(dom_id) = ln.dom_node else {
        return 0.0;
    };
    if ctx.doc.as_element(dom_id).is_some_and(|e| e.tag_name == "button")
        && ln.style.has_normal_line_height()
    {
        ln.style.line_height = form_control_line_height(ln.style.font_size);
    }
    // Inline descendants without their own boxes rebuild their fragment
    // rectangles on every flow pass; reused subtrees keep them relative to
    // their content origin. Record the previous fragment ids so delta capture
    // drops boxes whose inline element disappeared from the new fragments.
    if ctx.update_pass {
        for &(id, _) in &ln.inline_boxes {
            ctx.prune_ids.push(id);
        }
    }
    ln.inline_boxes.clear();
    ln.self_collapsing = false;
    let cx = ln.dims.content.x;
    let cy = ln.dims.content.y;
    let cw = ln.dims.content.width;
    let parent_multicol = multicol::Columns::new(ln, cw, pos_cb.height).is_some();

    // CSS Pseudo-Elements 4 §2.1 & §2.2: build the active `::first-line` and
    // `::first-letter` stack by combining ancestor pseudos propagated down the
    // first in-flow block path with this block container's own pseudos.
    // Explicit text declarations on this block override ancestor `::first-line`,
    // whereas `::first-letter` sits innermost around the first letter.
    let mut active_typo = incoming_typo.unwrap_or_default();
    if ln.style.own_text_props != 0 {
        for entry in &mut active_typo.first_line {
            entry.blocked |= ln.style.own_text_props;
        }
    }
    if ln.style.display != Display::Contents {
        if let Some(fl) = ln.style.first_line.as_deref() {
            active_typo.first_line.push(InheritedTypoPseudo {
                pseudo: fl.clone(),
                base: ln.style.clone(),
                blocked: 0,
            });
        }
        if let Some(flet) = ln.style.first_letter.as_deref() {
            active_typo.first_letter.push(InheritedTypoPseudo {
                pseudo: flet.clone(),
                base: ln.style.clone(),
                blocked: 0,
            });
        }
    }
    let mut first_line_open = true;

    let mut raw_kids = Vec::new();
    collect_flow_items_ex(ctx.doc, ctx.styles, dom_id, 0, true, &mut raw_kids);
    let is_bfc_root = ln.bfc_item
        || ln.style.float != FloatMode::None
        || is_out_of_flow(&ln.style)
        || ln.style.overflow_hidden
        || ln.style.display.establishes_bfc();
    let inherited_floats: Vec<(FloatMode, Rect)> = if is_bfc_root {
        Vec::new()
    } else {
        ctx.outer_floats.clone()
    };
    let mut propagated_floats: Vec<(FloatMode, Rect)> = Vec::new();
    let mut cursor_y = 0.0f32;
    let mut prev_margin_bottom = 0.0f32;
    let mut has_prev_block = false;
    let mut inline_batch: Vec<FlowItem> = Vec::new();
    // CSS 2.1 §8.3.1: the first in-flow block child's top margin collapses
    // with this box's top margin when this box has no top border/padding,
    // is not a BFC root or the root element, and does not float.
    let can_collapse_first_child = ln.dom_node != Some(ctx.root_dom)
        && !ln.bfc_item
        && ln.style.float == FloatMode::None
        && !is_out_of_flow(&ln.style)
        && !ln.style.overflow_hidden
        && !ln.style.display.establishes_bfc()
        && ln.dims.border.top == 0.0
        && ln.dims.padding.top == 0.0;

    let mut left_float_bottom = 0.0f32;
    let mut right_float_bottom = 0.0f32;
    let mut left_float_x = 0.0f32;
    let mut right_float_x = cw;
    // Floats from the enclosing non-BFC block remain in the same formatting
    // context: they affect `clear` and the placement of this block's own
    // floats, not only its line boxes.
    for &(side, r) in &inherited_floats {
        let bottom = (r.y + r.height) - cy;
        if bottom <= 0.0 {
            continue;
        }
        if side == FloatMode::Left {
            let right = (r.x + r.width) - cx;
            if bottom > left_float_bottom {
                left_float_bottom = bottom;
                left_float_x = right;
            } else if bottom > left_float_bottom - 0.5 {
                left_float_x = left_float_x.max(right);
            }
        } else if side == FloatMode::Right {
            let left = r.x - cx;
            if bottom > right_float_bottom {
                right_float_bottom = bottom;
                right_float_x = left;
            } else if bottom > right_float_bottom - 0.5 {
                right_float_x = right_float_x.min(left);
            }
        }
    }

    // Incremental pass: previous boxes of this container's children become
    // the reuse pool. Runs are rebuilt by the inline batches, so stale ones
    // go now; the leftover boxes the loop never matched are pruned at the end.
    let mut old_children: Vec<LayoutNode> = Vec::new();
    let mut old_index: HashMap<NodeId, usize> = HashMap::new();
    if ctx.update_pass {
        // The retained block's own runs are discarded here; entries keyed
        // by their text-node ids are evicted NOW — before the inline
        // batches re-cache the same (live) ids during this pass. Post-update
        // eviction would delete the fresh entries again. Children's runs are
        // handled by their own heads; leftovers by the end collector.
        let stale_run_ids: Vec<NodeId> =
            ln.text_runs.iter().map(|r| r.text_node).collect();
        if let Some(cache) = ctx.text_cache.as_deref_mut() {
            cache.remove_entries(&stale_run_ids);
        }
        if parent_multicol {
            // Column fragmentation appends to `children` while the reuse
            // pool is bypassed; retained contents would duplicate.
            ln.children.clear();
            ln.text_runs.clear();
            ln.last_baseline = None;
        } else {
            old_children = std::mem::take(&mut ln.children);
            ln.text_runs.clear();
            ln.last_baseline = None;
            for (i, old) in old_children.iter().enumerate() {
                if let Some(id) = old.dom_node {
                    old_index.insert(id, i);
                }
            }
        }
    }

    // Emit block-level `::before` pseudo-element (e.g. Acid2 `.nose div div:before`).
    // A floated block pseudo (common aspect-ratio spacer pattern such as
    // `content:""; display:block; padding-top:100%; float:left`) participates in
    // BFC float placement and must not advance the normal-flow cursor.
    if let Some(ref b_st) = ln.style.before_block && !is_out_of_flow(b_st) && generated::block(b_st) {
        let content = ln.style.before_content.as_deref().unwrap_or("").to_owned();
        let b_st_cloned = (**b_st).clone();
        if b_st_cloned.float != FloatMode::None {
            place_float_pseudo_box(
                ctx,
                ln,
                dom_id,
                true,
                &b_st_cloned,
                &content,
                cx,
                cy,
                cw,
                pos_cb,
                &mut cursor_y,
                &mut left_float_bottom,
                &mut right_float_bottom,
                &mut left_float_x,
                &mut right_float_x,
            );
        } else {
            let can_typo = first_line_open
                && !active_typo.is_empty()
                && matches!(
                    b_st_cloned.display,
                    Display::Block | Display::FlowRoot | Display::ListItem | Display::FlowRootListItem
                );
            let before_typo = can_typo.then(|| {
                let mut t = active_typo.clone();
                if b_st_cloned.own_text_props != 0 {
                    for entry in &mut t.first_line {
                        entry.blocked |= b_st_cloned.own_text_props;
                    }
                }
                t
            });
            let prev_consumed = ctx.consumed_first_line;
            ctx.consumed_first_line = false;
            let pbox = generated::layout_block_pseudo_with_typo(
                ctx,
                dom_id,
                Some(true),
                &b_st_cloned,
                &content,
                cx,
                cy + cursor_y,
                cw,
                pos_cb,
                None,
                before_typo.as_ref(),
            );
            let pseudo_consumed = ctx.consumed_first_line;
            ctx.consumed_first_line = prev_consumed || pseudo_consumed;
            if pseudo_consumed {
                first_line_open = false;
            }
            let pmb = pbox.dims.margin_box();
            prev_margin_bottom = pbox.dims.margin.bottom;
            cursor_y = (pmb.y - cy) + pmb.height;
            has_prev_block = true;
            ln.children.push(pbox);
        }
    }

    let mut first_batch = true;
    let mut flush_inline = |ctx: &mut LayoutSession<'_, '_>,
                        ln: &mut LayoutNode,
                        batch: &mut Vec<FlowItem>,
                        cur_y: &mut f32,
                        prev_mb: &mut f32,
                        has_prev: &mut bool,
                        first_line_open: &mut bool,
                        left_fb: &mut f32,
                        right_fb: &mut f32,
                        left_fx: &mut f32,
                        right_fx: &mut f32,
                        last: bool| {
        let before = std::mem::take(&mut first_batch) && generated::part(&ln.style, true).is_some();
        let after = last && generated::part(&ln.style, false).is_some();
        if batch.is_empty() && !before && !after {
            return;
        }
        let items = std::mem::take(batch);
        // Skip purely ASCII-whitespace inline batches between blocks (preserve `\u{00A0}` `&nbsp;`!)
        let only_ws = items.iter().all(|item| match *item {
            FlowItem::Node(id) => match &ctx.doc.nodes[id.0].kind {
                NodeKind::Text(t) => t.chars().all(is_css_collapsible_ws),
                _ => false,
            },
            FlowItem::Pseudo { .. } => false,
        });
        if only_ws && !before && !after {
            return;
        }
        let before_children = ln.children.len();
        let prev_consumed = ctx.consumed_first_line;
        ctx.consumed_first_line = false;
        let used_h = incremental::layout_batch(
            ctx,
            ln,
            &items,
            cx,
            cy + *cur_y,
            cw,
            pos_cb,
            before,
            after,
            (*first_line_open && !active_typo.is_empty()).then_some(&active_typo),
        );
        let inline_consumed = ctx.consumed_first_line;
        ctx.consumed_first_line = prev_consumed || inline_consumed;
        let mut emitted_float = false;
        for fc in &ln.children[before_children..] {
            if fc.style.float == FloatMode::None {
                continue;
            }
            emitted_float = true;
            let fmb = fc.dims.margin_box();
            let fy_top = fmb.y - cy;
            let fy_bot = (fmb.y + fmb.height) - cy;
            if fc.style.float == FloatMode::Left {
                let fx_right = (fmb.x + fmb.width - cx).max(0.0);
                if fy_top >= *left_fb - 0.5 {
                    *left_fx = fx_right;
                } else if fy_bot > *left_fb - 0.5 {
                    *left_fx = (*left_fx).max(fx_right);
                }
                *left_fb = (*left_fb).max(fy_bot);
            } else if fc.style.float == FloatMode::Right {
                let fx_left = (fmb.x - cx).max(0.0);
                if fy_top >= *right_fb - 0.5 {
                    *right_fx = fx_left;
                } else if fy_bot > *right_fb - 0.5 {
                    *right_fx = (*right_fx).min(fx_left);
                }
                *right_fb = (*right_fb).max(fy_bot);
            }
        }
        if inline_consumed || emitted_float {
            *first_line_open = false;
            ctx.consumed_first_line = true;
        }
        if used_h == 0.0 {
            if emitted_float {
                *has_prev = true;
            }
            return;
        }
        *cur_y += used_h;
        *prev_mb = 0.0;
        *has_prev = true;
        *first_line_open = false;
        ctx.consumed_first_line = true;
    };

    let mut kid_idx = 0usize;
    while kid_idx < raw_kids.len() {
        let item = raw_kids[kid_idx];
        kid_idx += 1;
        let child_id = match item {
            FlowItem::Pseudo { owner, before } => {
                let Some(ost) = ctx.styles.get(&owner).cloned() else {
                    continue;
                };
                let (Some(p_st), content) = (
                    if before { ost.before_block.as_deref() } else { ost.after_block.as_deref() },
                    if before { ost.before_content.as_deref().unwrap_or("") } else { ost.after_content.as_deref().unwrap_or("") },
                ) else {
                    continue;
                };
                if !generated::block(p_st) {
                    inline_batch.push(item);
                    continue;
                }
                if p_st.float != FloatMode::None && p_st.clear == ClearMode::None {
                    place_float_pseudo_box(
                        ctx,
                        ln,
                        owner,
                        before,
                        p_st,
                        content,
                        cx,
                        cy,
                        cw,
                        pos_cb,
                        &mut cursor_y,
                        &mut left_float_bottom,
                        &mut right_float_bottom,
                        &mut left_float_x,
                        &mut right_float_x,
                    );
                    continue;
                }
                flush_inline(
                    ctx,
                    ln,
                    &mut inline_batch,
                    &mut cursor_y,
                    &mut prev_margin_bottom,
                    &mut has_prev_block,
                    &mut first_line_open,
                    &mut left_float_bottom,
                    &mut right_float_bottom,
                    &mut left_float_x,
                    &mut right_float_x,
                    false,
                );
                let clear_target = match p_st.clear {
                    ClearMode::Left => left_float_bottom,
                    ClearMode::Right => right_float_bottom,
                    ClearMode::Both => left_float_bottom.max(right_float_bottom),
                    ClearMode::None => 0.0,
                };
                if p_st.clear != ClearMode::None && clear_target > cursor_y {
                    cursor_y = cursor_y.max(clear_target);
                }
                if cursor_y >= left_float_bottom {
                    left_float_x = 0.0;
                }
                if cursor_y >= right_float_bottom {
                    right_float_x = cw;
                }
                if p_st.float != FloatMode::None {
                    place_float_pseudo_box(
                        ctx,
                        ln,
                        owner,
                        before,
                        p_st,
                        content,
                        cx,
                        cy,
                        cw,
                        pos_cb,
                        &mut cursor_y,
                        &mut left_float_bottom,
                        &mut right_float_bottom,
                        &mut left_float_x,
                        &mut right_float_x,
                    );
                    continue;
                }
                let child_mt = p_st.margin_top.resolve_or(cw, 0.0);
                let start_y = if has_prev_block {
                    cursor_y - child_mt + if child_mt >= 0.0 && prev_margin_bottom >= 0.0 {
                        child_mt.max(prev_margin_bottom) - prev_margin_bottom
                    } else {
                        child_mt
                    }
                } else {
                    cursor_y
                };
                let can_typo = first_line_open
                    && !active_typo.is_empty()
                    && matches!(
                        p_st.display,
                        Display::Block | Display::FlowRoot | Display::ListItem | Display::FlowRootListItem
                    );
                let pseudo_typo = can_typo.then(|| {
                    let mut t = active_typo.clone();
                    let mut extra_blocked = p_st.own_text_props;
                    let mut cur = Some(owner);
                    let mut steps = 0usize;
                    while let Some(anc) = cur {
                        if anc == dom_id || steps > 64 {
                            break;
                        }
                        if let Some(st) = ctx.styles.get(&anc) {
                            extra_blocked |= st.own_text_props;
                        }
                        cur = ctx.doc.nodes.get(anc.0).and_then(|n| n.parent);
                        steps += 1;
                    }
                    if extra_blocked != 0 {
                        for entry in &mut t.first_line {
                            entry.blocked |= extra_blocked;
                        }
                    }
                    t
                });
                let prev_consumed = ctx.consumed_first_line;
                ctx.consumed_first_line = false;
                let pbox = generated::layout_block_pseudo_with_typo(
                    ctx,
                    owner,
                    Some(before),
                    p_st,
                    content,
                    cx,
                    cy + start_y,
                    cw,
                    pos_cb,
                    None,
                    pseudo_typo.as_ref(),
                );
                let pseudo_consumed = ctx.consumed_first_line;
                ctx.consumed_first_line = prev_consumed || pseudo_consumed;
                if pseudo_consumed {
                    first_line_open = false;
                }
                let pmb = pbox.dims.margin_box();
                prev_margin_bottom = pbox.dims.margin.bottom;
                cursor_y = (pmb.y - cy) + pmb.height;
                has_prev_block = true;
                ln.children.push(pbox);
                continue;
            }
            FlowItem::Node(id) => id,
        };

        // CSS 2.1 §17.2.1: wrap contiguous runs of table-internal siblings (including
        // across `display: contents` boundaries and mixed with non-table siblings) in
        // an anonymous `Display::Table` box.
        if table::is_table_internal_child(ctx.doc, ctx.styles, child_id) {
            flush_inline(
                ctx,
                ln,
                &mut inline_batch,
                &mut cursor_y,
                &mut prev_margin_bottom,
                &mut has_prev_block,
                &mut first_line_open,
                &mut left_float_bottom,
                &mut right_float_bottom,
                &mut left_float_x,
                &mut right_float_x,
                false,
            );
            let mut run = vec![child_id];
            while kid_idx < raw_kids.len() {
                match raw_kids[kid_idx] {
                    FlowItem::Node(next_id) => {
                        if table::is_table_internal_child(ctx.doc, ctx.styles, next_id) {
                            run.push(next_id);
                            kid_idx += 1;
                        } else if matches!(&ctx.doc.nodes[next_id.0].kind, NodeKind::Text(t) if t.chars().all(is_css_collapsible_ws)) {
                            kid_idx += 1;
                        } else if let Some(nst) = ctx.styles.get(&next_id)
                            && (used_display(ctx.doc, next_id, nst) == Display::None || is_out_of_flow(nst))
                        {
                            if is_out_of_flow(nst) && nst.top.is_auto() && nst.bottom.is_auto() {
                                ctx.static_positions.insert(next_id, StaticPosition { x: 0., y: cursor_y });
                            }
                            kid_idx += 1;
                        } else {
                            break;
                        }
                    }
                    FlowItem::Pseudo { .. } => break,
                }
            }
            let table_box = table::layout_anonymous_table_run(
                ctx,
                ln,
                &run,
                cx,
                cy + cursor_y,
                cw,
                pos_cb,
            );
            let tmb = table_box.dims.margin_box();
            cursor_y = ((tmb.y + tmb.height) - cy).max(cursor_y);
            prev_margin_bottom = 0.0;
            has_prev_block = true;
            first_line_open = false;
            ctx.consumed_first_line = true;
            ln.children.push(table_box);
            continue;
        }

        if is_inline_level_child(ctx.doc, ctx.styles, child_id) {
            let mut nested_floats = Vec::new();
            collect_nested_floats(ctx, child_id, &mut nested_floats);
            for fid in nested_floats {
                if let Some(fst) = ctx.styles.get(&fid).cloned() {
                    place_float_box(
                        ctx,
                        ln,
                        fid,
                        &fst,
                        cx,
                        cy,
                        cw,
                        pos_cb,
                        &mut cursor_y,
                        &mut left_float_bottom,
                        &mut right_float_bottom,
                        &mut left_float_x,
                        &mut right_float_x,
                    );
                }
            }
            inline_batch.push(FlowItem::Node(child_id));
            continue;
        }

        let Some(mut cst) = ctx.styles.get(&child_id).cloned() else {
            continue;
        };
        let used_disp = used_display(ctx.doc, child_id, &cst);
        if used_disp == Display::None {
            continue;
        }
        if used_disp != cst.display {
            cst.display = used_disp;
        }
        if is_out_of_flow(&cst) {
            if needs_inline_position(&cst)
                || (!inline_batch.is_empty() && cst.top.is_auto() && cst.bottom.is_auto())
            {
                inline_batch.push(FlowItem::Node(child_id));
            } else if cst.top.is_auto() && cst.bottom.is_auto() {
                ctx.static_positions.insert(child_id, StaticPosition { x: 0., y: cursor_y });
            }
            continue;
        }

        // Handle inline-adjacent `float: left | right` (without breaking an open inline line
        // when `clear: none`, per CSS2.1 §9.5 — e.g. Acid3 `#instructions span`)
        if cst.float != FloatMode::None && cst.clear == ClearMode::None {
            place_float_box(
                ctx,
                ln,
                child_id,
                &cst,
                cx,
                cy,
                cw,
                pos_cb,
                &mut cursor_y,
                &mut left_float_bottom,
                &mut right_float_bottom,
                &mut left_float_x,
                &mut right_float_x,
            );
            continue;
        }

        flush_inline(
            ctx,
            ln,
            &mut inline_batch,
            &mut cursor_y,
            &mut prev_margin_bottom,
            &mut has_prev_block,
            &mut first_line_open,
            &mut left_float_bottom,
            &mut right_float_bottom,
            &mut left_float_x,
            &mut right_float_x,
            false,
        );

        // Handle CSS `clear`
        let clear_target = match cst.clear {
            ClearMode::Left => left_float_bottom,
            ClearMode::Right => right_float_bottom,
            ClearMode::Both => left_float_bottom.max(right_float_bottom),
            ClearMode::None => 0.0,
        };
        // A float can impose a lower bound. Once normal flow has passed
        // its bottom edge, subsequent cleared siblings must not move back.
        // Clearance of a cleared float positions only that float;
        // subsequent in-flow content keeps the normal-flow cursor.
        let is_floating = cst.float != FloatMode::None;
        let cleared_float = cst.clear != ClearMode::None && clear_target > cursor_y;
        if cleared_float && !is_floating {
            cursor_y = cursor_y.max(clear_target);
        }

        if cursor_y >= left_float_bottom {
            left_float_x = 0.0;
        }
        if cursor_y >= right_float_bottom {
            right_float_x = cw;
        }

        // Handle `float: left | right`
        if is_floating {
            let mut float_cursor_y = cursor_y;
            place_float_box(
                ctx,
                ln,
                child_id,
                &cst,
                cx,
                cy,
                cw,
                pos_cb,
                &mut float_cursor_y,
                &mut left_float_bottom,
                &mut right_float_bottom,
                &mut left_float_x,
                &mut right_float_x,
            );
            continue;
        }

        // Normal block child with vertical sibling margin collapsing.
        // The child's effective top margin includes that of its first in-flow
        // block descendants when margins collapse through it.
        let child_mt = cst.margin_top.resolve_or(cw, 0.0);
        let child_top_set = effective_top_margin_set(ctx, child_id, &cst, cw);
        let border_rel = if cleared_float {
            clear_target
        } else if has_prev_block {
            let prev_set = MarginSet::from_margin(prev_margin_bottom);
            (cursor_y - prev_margin_bottom) + prev_set.adjoin(child_top_set).value()
        } else if can_collapse_first_child {
            // The first child's top margin collapsed into this box's effective
            // top margin, which the parent used to place this border box.
            0.0
        } else {
            child_top_set.value()
        };
        let border_rel = if cst.clear != ClearMode::None && clear_target > 0.0 {
            border_rel.max(clear_target)
        } else {
            border_rel
        };

        let (mut cbox, reused, old_style_matches) = match old_index.get(&child_id).copied() {
            Some(i) => {
                let old = std::mem::take(&mut old_children[i]);
                let same = old.style == cst && old.reuse.is_some();
                (old, true, same)
            }
            None => (LayoutNode::new(Some(child_id), cst.clone()), false, false),
        };
        old_index.remove(&child_id);
        cbox.style = cst.clone();
        cbox.is_fixed = cst.position == ferrum_css::Position::Fixed;
        // `layout_normal_flow` adds the child's own top margin to the slot
        // origin, so pass an origin that yields the collapsed border position.
        let mut child_start_y = border_rel - child_mt;
        let mut slot_x = cx;
        let mut slot_w = cw;
        // CSS 2.1 §9.5: only block containers that establish an independent
        // formatting context (e.g. `overflow: hidden`, `display: flow-root`)
        // narrow their border box beside outer floats. An ordinary block box
        // keeps the full containing-block width; only its line boxes avoid
        // the floats (handled by the inline layout via float exclusions).
        let explicit_bfc = cst.overflow_hidden || cst.display.establishes_bfc();
        if explicit_bfc {
            // CSS 2.1 §9.5: an independent BFC (e.g. `display: flow-root`) must not overlap
            // outer floats. Narrow it to the space between floats, or drop below the higher
            // float if its definite outer width does not fit. Percentage sizing remains
            // relative to the original containing block width `cw`.
            let (cpad, cbdr, cmar) = resolve_edges(&cst, cw);
            let horiz_pb = cpad.horizontal() + cbdr.horizontal();
            let to_content = |v: f32| {
                if cst.box_sizing == BoxSizing::BorderBox {
                    (v - horiz_pb).max(0.0)
                } else {
                    v.max(0.0)
                }
            };
            let req_w = cst
                .width
                .resolve(cw)
                .map(|w| {
                    let mut content = to_content(w);
                    if let Some(max_w) = cst.max_width.resolve(cw) {
                        content = content.min(to_content(max_w));
                    }
                    if let Some(min_w) = cst.min_width.resolve(cw) {
                        content = content.max(to_content(min_w));
                    }
                    content + horiz_pb + cmar.horizontal()
                })
                .or_else(|| {
                    cst.min_width
                        .resolve(cw)
                        .map(|mw| to_content(mw) + horiz_pb + cmar.horizontal())
                });
            loop {
                let cur_l = if child_start_y < left_float_bottom { left_float_x } else { 0.0 };
                let cur_r = if child_start_y < right_float_bottom { right_float_x } else { cw };
                let raw_avail = cur_r - cur_l;
                let avail = raw_avail.max(0.0);
                let fits = match req_w {
                    Some(rw) => raw_avail + 0.01 >= rw,
                    None => raw_avail >= 0.0,
                };
                if fits || (cur_l == 0.0 && cur_r == cw) {
                    slot_x = cx + cur_l;
                    slot_w = avail;
                    break;
                }
                let next_y = match (child_start_y < left_float_bottom, child_start_y < right_float_bottom) {
                    (true, true) => left_float_bottom.min(right_float_bottom),
                    (true, false) => left_float_bottom,
                    (false, true) => right_float_bottom,
                    (false, false) => break,
                };
                if next_y <= child_start_y {
                    break;
                }
                child_start_y = next_y;
            }
        }
        let can_propagate_typo = first_line_open
            && matches!(
                cbox.style.display,
                Display::Block | Display::FlowRoot | Display::ListItem | Display::FlowRootListItem
            );
        if can_propagate_typo && !active_typo.is_empty() {
            let mut contents_blocked = 0u16;
            let mut cur = ctx.doc.nodes.get(child_id.0).and_then(|n| n.parent);
            let mut steps = 0usize;
            while let Some(anc) = cur {
                if anc == dom_id || steps > 64 {
                    break;
                }
                if let Some(st) = ctx.styles.get(&anc) {
                    contents_blocked |= st.own_text_props;
                }
                cur = ctx.doc.nodes.get(anc.0).and_then(|n| n.parent);
                steps += 1;
            }
            let mut child_typo = active_typo.clone();
            if contents_blocked != 0 {
                for entry in &mut child_typo.first_line {
                    entry.blocked |= contents_blocked;
                }
            }
            ctx.pending_typo = Some(child_typo);
        }
        let prev_consumed = ctx.consumed_first_line;
        ctx.consumed_first_line = false;
        // Incremental reuse: an unchanged block child with an identical slot
        // context keeps its previous subtree, only translated to its new slot
        // origin. Every condition here is conservative; anything unproven
        // falls through to the full layout below.
        // Floats interact through physical positions accumulated across
        // siblings and inherited outer float exclusions. Reuse is safe only
        // when no enclosing/previous float currently overlaps this child's
        // slot and none overlapped it when it was laid out (`ReuseCtx`).
        let child_clear_y = cy + child_start_y;
        let float_above_slot = |r: Rect| r.y + r.height <= child_clear_y + 0.5;
        let floats_clear = inherited_floats
            .iter()
            .all(|&(_, r)| float_above_slot(r))
            && propagated_floats
                .iter()
                .all(|&(_, r)| float_above_slot(r))
            && ln.children.iter().all(|c| {
                if c.style.float == FloatMode::None {
                    return true;
                }
                float_above_slot(c.dims.margin_box())
            });
        let child_ctx = ReuseCtx {
            slot_w_bits: slot_w.to_bits(),
            containing_w_bits: cw.to_bits(),
            cb_h_bits: pos_cb.height.to_bits(),
            cb_h_definite: cb_height_definite,
            ordinal: ctx.list_ordinal(child_id) as u32,
            floats_clear,
            centered: ln.style.text_align == ferrum_css::TextAlign::WebkitCenter
                && matches!(cst.display, Display::Table)
                && cst.float == FloatMode::None
                && !is_out_of_flow(&cst),
        };
        let reuse_ok = reused
            && old_style_matches
            && !cbox.has_oof
            && !cbox.has_float
            && !cbox.has_list_item
            && !cbox.has_inline_relative
            && active_typo.is_empty()
            && !parent_multicol
            && child_ctx.floats_clear
            && left_float_bottom == 0.0
            && right_float_bottom == 0.0
            && left_float_x == 0.0
            && right_float_x == cw
            && ctx.doc.shadow_root(child_id).is_none()
            && ctx.doc.assigned_slot(child_id).is_none()
            && !matches!(&cbox.style.after_block, Some(a)
                if a.clear != ClearMode::None && !is_out_of_flow(a) && generated::block(a) && cbox.style.height.is_auto())
            && !ctx.style_dirty_all
            && !ctx.style_dirty_roots.contains(&child_id)
            && cbox.reuse == Some(child_ctx)
            && ctx.doc.subtree_mutation(child_id) == cbox.reuse_stamp;
        if reuse_ok {
            let (mar, bdr, pad) = (cbox.dims.margin, cbox.dims.border, cbox.dims.padding);
            // Anchor the reused box to its new flow origin exactly like a
            // fresh layout would (slot origin + box edges). Its previous
            // visual offsets are dropped here; the placement walk re-applies
            // them afterwards from the fresh style, keeping the cursor math
            // in this loop identical to the cold path.
            let old_origin_x = cbox.dims.content.x - mar.left - bdr.left - pad.left;
            let old_origin_y = cbox.dims.content.y - mar.top - bdr.top - pad.top;
            let translate_x = slot_x - old_origin_x;
            let translate_y = cy + child_start_y - old_origin_y;
            // `translate_subtree` stamps the active epoch on every moved
            // node, so delta capture refreshes this reused subtree's bounds
            // without forcing a full-tree copy.
            cbox.translate_subtree(translate_x, translate_y);
            cbox.applied_offset = (0., 0.);
            cbox.applied_transform = (0., 0.);
        } else {
            // A fresh layout assumes no visual offset has been applied yet;
            // the reused box carries its previous pass's bookkeeping. Markers
            // are re-attached only for current list items, so the stale one
            // (the element may have left the list) goes now.
            cbox.list_marker = None;
            cbox.applied_offset = (0., 0.);
            cbox.applied_transform = (0., 0.);
            // A former flex/grid item re-enters normal flow: its item BFC
            // flag would wrongly suppress child margin collapse. Arrange
            // paths re-set it when the box stays an item.
            cbox.bfc_item = false;
            let replaced_like = cst.content_url.is_some()
                || ctx.doc.as_element(child_id).is_some_and(|e| {
                    matches!(
                        e.tag_name.as_str(),
                        "img" | "svg" | "canvas" | "video" | "audio" | "input"
                            | "textarea" | "select" | "button" | "fieldset"
                            | "object" | "br"
                    )
                });
            if replaced_like {
                // Replaced boxes resolve intrinsic dimensions and return
                // before the block-child cleanup, so previous fallback
                // contents and the old natural height (used by the planner
                // to defer replaced foreground painting) must go.
                cbox.children.clear();
                cbox.text_runs.clear();
                cbox.last_baseline = None;
                cbox.natural_height = None;
                cbox.grid_extent = [0., 0.];
            } else if matches!(
                cbox.style.display,
                Display::Flex
                    | Display::InlineFlex
                    | Display::Grid
                    | Display::InlineGrid
                    | Display::Table
                    | Display::InlineTable
            ) {
                // Flex/grid/table item arrangement appends to `children`;
                // stale items and direct-text runs from the previous pass
                // must go (new anonymous text items would duplicate them).
                // Collect their cache ids first: the dropped children cannot
                // report their own runs, and finish_retain keeps the rest.
                for old in cbox.children.iter() {
                    collect_anon_prune_ids(old, &mut ctx.prune_ids);
                    for r in &old.text_runs {
                        ctx.prune_ids.push(r.text_node);
                    }
                }
                cbox.children.clear();
                cbox.text_runs.clear();
                cbox.last_baseline = None;
                // The grid may return early without re-assigning extents.
                cbox.grid_extent = [0., 0.];
            }
            let mut child_floats = inherited_floats.clone();
            for c in &ln.children {
                if c.style.float != FloatMode::None {
                    child_floats.push((c.style.float, c.dims.margin_box()));
                }
            }
            child_floats.extend(propagated_floats.iter().copied());
            let saved_floats = std::mem::replace(&mut ctx.outer_floats, child_floats);
            layout_block_in_slot(ctx, &mut cbox, slot_x, cy + child_start_y, cw, slot_w, pos_cb);
            ctx.outer_floats = saved_floats;
        }
        ctx.pending_typo = None;
        cbox.reuse = Some(child_ctx);
        cbox.reuse_stamp = ctx.doc.subtree_mutation(child_id);
        let child_consumed = ctx.consumed_first_line || !can_propagate_typo;
        ctx.consumed_first_line = prev_consumed || child_consumed;
        if child_consumed {
            first_line_open = false;
        }

        // CSS2.1 §9.5: propagate floats from non-BFC block children (e.g. Acid1 `<ul>`, `<dl>`)
        // up to the enclosing BFC so sibling floats and `clear` see them accurately.
        let child_is_bfc = cbox.style.float != FloatMode::None
            || is_out_of_flow(&cbox.style)
            || cbox.style.overflow_hidden
            || cbox.style.display.establishes_bfc();
        if !child_is_bfc {
            let mut escaped = Vec::new();
            collect_escaped_floats(&cbox, &mut escaped);
            for (side, fmb) in escaped {
                let fy_top = fmb.y - cy;
                let fy_bot = (fmb.y + fmb.height) - cy;
                propagated_floats.push((side, fmb));
                if side == FloatMode::Left {
                    let fx_right = (fmb.x + fmb.width - cx).max(0.0);
                    if fy_top > cursor_y + 0.5 {
                        cursor_y = fy_top;
                        left_float_x = fx_right;
                    } else if fy_bot > left_float_bottom - 0.5 {
                        left_float_x = left_float_x.max(fx_right);
                    }
                    left_float_bottom = left_float_bottom.max(fy_bot);
                } else if side == FloatMode::Right {
                    let fx_left = (fmb.x - cx).max(0.0);
                    if fy_top > cursor_y + 0.5 {
                        cursor_y = fy_top;
                        right_float_x = fx_left;
                    } else if fy_bot > right_float_bottom - 0.5 {
                        right_float_x = right_float_x.min(fx_left);
                    }
                    right_float_bottom = right_float_bottom.max(fy_bot);
                }
            }
            // CSS 2.1 §9.5.2: a non-BFC child whose `::after` clears floats (e.g.
            // `.clearfix::after { clear: both }`) clears floats in the enclosing BFC.
            if let Some(a_st) = cbox.style.after_block.as_deref()
                && a_st.clear != ClearMode::None
                && !is_out_of_flow(a_st)
                && generated::block(a_st)
                && cbox.style.height.is_auto()
            {
                let parent_clear = match a_st.clear {
                    ClearMode::Left => left_float_bottom,
                    ClearMode::Right => right_float_bottom,
                    ClearMode::Both => left_float_bottom.max(right_float_bottom),
                    ClearMode::None => 0.0,
                };
                let cbox_bot = cbox.dims.border_box().bottom() - cy;
                if parent_clear > cbox_bot {
                    cbox.dims.content.height += parent_clear - cbox_bot;
                }
            }
        }

        let c_bb = cbox.dims.border_box();
        let child_self_collapsing = cbox.self_collapsing
            && c_bb.height <= 0.5
            && cst.clear == ClearMode::None
            && !cleared_float;
        if child_self_collapsing {
            // CSS 2.1 §8.3.1: an empty self-collapsing block collapses its
            // top and bottom margins (and the preceding sibling's bottom
            // margin) into a single margin, which the cursor advances by once.
            let base = if has_prev_block { cursor_y - prev_margin_bottom } else { cursor_y };
            let prev_set = if has_prev_block {
                MarginSet::from_margin(prev_margin_bottom)
            } else {
                MarginSet::default()
            };
            let combined = prev_set
                .adjoin(child_top_set)
                .adjoin(MarginSet::from_margin(cbox.dims.margin.bottom))
                .value();
            cursor_y = base + combined;
            prev_margin_bottom = combined;
            has_prev_block = true;
        } else {
            prev_margin_bottom = cbox.dims.margin.bottom;
            // CSS2.1 §9.4.3: relative positioning offset does not affect normal-flow cursor_y.
            // Keep `cursor_y` monotonic when a non-BFC child propagated a lower wrapped float row.
            let next_cursor_y = (c_bb.y + c_bb.height + cbox.dims.margin.bottom) - cy;
            cursor_y = if !child_is_bfc && c_bb.height <= 0.5 && cursor_y > next_cursor_y {
                cursor_y
            } else {
                next_cursor_y
            };
            has_prev_block = true;
        }
        if let Some(offset) = cbox.last_baseline {
            ln.last_baseline = Some(cbox.dims.content.y + offset - ln.dims.content.y);
        }
        ln.children.push(cbox);
    }

    flush_inline(
        ctx,
        ln,
        &mut inline_batch,
        &mut cursor_y,
        &mut prev_margin_bottom,
        &mut has_prev_block,
        &mut first_line_open,
        &mut left_float_bottom,
        &mut right_float_bottom,
        &mut left_float_x,
        &mut right_float_x,
        true,
    );

    // Emit block-level `::after` pseudo-element (e.g. Acid2 `.nose div :after`)
    if let Some(ref a_st) = ln.style.after_block && !is_out_of_flow(a_st) && generated::block(a_st) {
        let content = ln.style.after_content.as_deref().unwrap_or("");
        let child_mt = a_st.margin_top.resolve_or(cw, 0.0);
        let start_y = if has_prev_block {
            cursor_y - child_mt + if child_mt >= 0.0 && prev_margin_bottom >= 0.0 {
                child_mt.max(prev_margin_bottom) - prev_margin_bottom
            } else {
                child_mt
            }
        } else {
            cursor_y
        };
        // Clearfix `::after { content:""; display:block; clear:both }` must be
        // placed below preceding floats and grow the parent's auto height.
        let clear_target = match a_st.clear {
            ClearMode::Left => left_float_bottom,
            ClearMode::Right => right_float_bottom,
            ClearMode::Both => left_float_bottom.max(right_float_bottom),
            ClearMode::None => 0.0,
        };
        let start_y = if a_st.clear != ClearMode::None && clear_target > start_y {
            (clear_target - child_mt).max(start_y)
        } else {
            start_y
        };
        let can_typo = first_line_open
            && !active_typo.is_empty()
            && matches!(
                a_st.display,
                Display::Block | Display::FlowRoot | Display::ListItem | Display::FlowRootListItem
            );
        let after_typo = can_typo.then(|| {
            let mut t = active_typo.clone();
            if a_st.own_text_props != 0 {
                for entry in &mut t.first_line {
                    entry.blocked |= a_st.own_text_props;
                }
            }
            t
        });
        let pbox = generated::layout_block_pseudo_with_typo(
            ctx,
            dom_id,
            Some(false),
            a_st,
            content,
            cx,
            cy + start_y,
            cw,
            pos_cb,
            None,
            after_typo.as_ref(),
        );
        let pmb = pbox.dims.margin_box();
        cursor_y = (pmb.y - cy) + pmb.height;
        ln.children.push(pbox);
    }

    let establishes_bfc = ln.bfc_item
        || ln.style.float != FloatMode::None
        || is_out_of_flow(&ln.style)
        || ln.style.overflow_hidden
        || ln.style.display.establishes_bfc();
    // Incremental pass: boxes the loop never matched belong to removed or
    // reshuffled children — collect their DOM nodes so callers prune side
    // tables (the boxes themselves drop here).
    for (id, i) in old_index.iter() {
        collect_prune_ids(&old_children[*i], *id, &mut ctx.prune_ids);
    }
    let mut auto_h = if establishes_bfc {
        cursor_y.max(left_float_bottom).max(right_float_bottom)
    } else {
        cursor_y
    };
    // CSS2.1 §10.7: `min-height` resolves against the box sizing. Compare the
    // content height with the content-box minimum so border-box boxes collapse
    // the trailing child margin outward just like Blink.
    let vert_pb = ln.dims.padding.vertical() + ln.dims.border.vertical();
    let min_h = resolve_height_len(&ln.style.min_height, pos_cb.height).map(|h| {
        if ln.style.box_sizing == BoxSizing::BorderBox {
            (h - vert_pb).max(0.0)
        } else {
            h.max(0.0)
        }
    });
    let min_h_zero = min_h.is_none_or(|h| h <= 0.0);
    // CSS 2.1 §8.3.1 & §10.6.3: the bottom margin of an auto-height block box
    // with no bottom border/padding collapses with its last in-flow child's
    // bottom margin, so it is excluded from the parent's content height and
    // folded into the parent's own margin. Blink does the same for a non-zero
    // min-height that does not bind, and absorbs the trailing margin instead
    // when min-height sets the height.
    if !establishes_bfc
        && ln.style.height.is_auto()
        && ln.style.aspect_ratio.is_none()
        && ln.dims.border.bottom == 0.0
        && ln.dims.padding.bottom == 0.0
        && has_prev_block
    {
        let content_h = auto_h - prev_margin_bottom;
        auto_h = content_h;
        let min_h = min_h.unwrap_or(0.0).max(0.0);
        if min_h_zero || content_h >= min_h {
            ln.dims.margin.bottom = collapse_margin_set([ln.dims.margin.bottom, prev_margin_bottom]);
        }
    }
    let zero_height = match resolve_height_len(&ln.style.height, pos_cb.height) {
        Some(h) => h <= 0.0,
        None => auto_h <= 0.0,
    };
    ln.self_collapsing = !establishes_bfc
        && ln.style.float == FloatMode::None
        && !is_out_of_flow(&ln.style)
        && ln.style.clear == ClearMode::None
        && ln.style.aspect_ratio.is_none()
        && min_h_zero
        && zero_height
        && ln.dims.border.top == 0.0
        && ln.dims.border.bottom == 0.0
        && ln.dims.padding.top == 0.0
        && ln.dims.padding.bottom == 0.0
        && ln.text_runs.is_empty()
        && ln.children.iter().all(|c| {
            is_out_of_flow(&c.style)
                || c.style.float != FloatMode::None
                || c.self_collapsing
        });
    auto_h
}

/// Records the DOM ids and cached TEXT-node ids of a dropped subtree for
/// side-table pruning: `TextLayoutCache` entries are keyed by text-node id.
fn collect_prune_ids(box_node: &LayoutNode, id: NodeId, out: &mut Vec<NodeId>) {
    out.push(id);
    for &(inline_id, _) in &box_node.inline_boxes {
        out.push(inline_id);
    }
    for r in &box_node.text_runs {
        out.push(r.text_node);
    }
    for c in &box_node.children {
        if let Some(cid) = c.dom_node {
            collect_prune_ids(c, cid, out);
        } else {
            collect_anon_prune_ids(c, out);
        }
    }
}

fn collect_anon_prune_ids(box_node: &LayoutNode, out: &mut Vec<NodeId>) {
    for &(inline_id, _) in &box_node.inline_boxes {
        out.push(inline_id);
    }
    for r in &box_node.text_runs {
        out.push(r.text_node);
    }
    for c in &box_node.children {
        if let Some(cid) = c.dom_node {
            collect_prune_ids(c, cid, out);
        } else {
            collect_anon_prune_ids(c, out);
        }
    }
}

// ============================================================================
// Inline Formatting Context (TrueType Word-Wrapping & Inline-Block Alignment)
// ============================================================================

enum InlineAtom {
    Word {
        text_node: NodeId,
        style_node: NodeId,
        style: ComputedStyle,
        text: String,
        /// Untransformed original word text when `style.text_transform` changed `text`,
        /// so `::first-line` / `::first-letter` overrides (e.g. `text-transform: none`)
        /// transform from the original casing.
        raw_text: Option<String>,
        width: f32,
        ascent: f32,
        line_h: f32,
        leading_space: f32,
        /// True when CSS line-breaking allows a soft wrap before this atom
        /// (inter-word space, breakable CJK/Thai boundary, long-token chunk).
        break_before: bool,
        /// Cumulative upward baseline shift from `vertical-align` on this
        /// text's inline box and its inline ancestors (positive raises).
        vertical_shift: f32,
        inline_bg: Option<[u8; 4]>,
        no_inline_box: bool,
        first_line_blocked: u16,
    },
    LineBreak,
    Anchor(InlineAnchor),
    AtomicBox {
        node: LayoutNode,
        outer_ws: WhiteSpace,
    },
}

#[derive(Clone, Copy)]
enum InlineAnchor {
    Positioned(NodeId),
    Empty(NodeId),
    Start(NodeId),
    End(NodeId),
    /// Start/end markers for every inline element's bounds rectangle, so DOM
    /// nodes without a LayoutNode (e.g. nested `sup > a`) still have a rect.
    BoundsStart(NodeId),
    BoundsEnd(NodeId),
}

fn needs_inline_position(style: &ComputedStyle) -> bool {
    (style.original_display_inline || style.display.is_inline_outside())
        && ((style.top.is_auto() && style.bottom.is_auto())
            || (style.left.is_auto() && style.right.is_auto()))
}

/// Propagates an active outer `unicode-bidi: bidi-override` / `isolate-override` (and its
/// governing `direction`) onto participating inline elements and text runs whose own
/// `unicode-bidi` is `normal`, walking any intermediate `display: contents` ancestors up to
/// `stop_at` (CSS Writing Modes 3 §§2.1–2.2).
fn apply_active_bidi_override(
    styles: &HashMap<NodeId, ComputedStyle>,
    doc: &Document,
    mut cur: Option<NodeId>,
    stop_at: NodeId,
    inherited_style: &ComputedStyle,
    target: &mut ComputedStyle,
) {
    if target.unicode_bidi != ferrum_css::UnicodeBidi::Normal {
        return;
    }
    let mut steps = 0usize;
    let mut reached_stop = false;
    while let Some(anc) = cur {
        if anc == stop_at {
            reached_stop = true;
            break;
        }
        if steps > 64 {
            break;
        }
        if let Some(st) = styles.get(&anc)
            && st.unicode_bidi != ferrum_css::UnicodeBidi::Normal
        {
            if st.unicode_bidi.is_override() {
                target.unicode_bidi = st.unicode_bidi;
                target.direction_rtl = st.direction_rtl;
            }
            return;
        }
        cur = doc.nodes.get(anc.0).and_then(|n| n.parent);
        steps += 1;
    }
    if reached_stop && inherited_style.unicode_bidi.is_override() {
        target.unicode_bidi = inherited_style.unicode_bidi;
        target.direction_rtl = inherited_style.direction_rtl;
    }
}

fn text_in_button_chain(
    doc: &ferrum_html::Document,
    styles: &HashMap<NodeId, ComputedStyle>,
    text_id: NodeId,
) -> bool {
    let mut cur = doc.nodes.get(text_id.0).and_then(|n| n.parent);
    let mut steps = 0usize;
    while let Some(id) = cur {
        if steps > 64 {
            return false;
        }
        steps += 1;
        let Some(el) = doc.as_element(id) else {
            return false;
        };
        if el.tag_name == "button" {
            return true;
        }
        if styles.get(&id).is_some_and(|st| st.display.is_block_outside()) {
            return false;
        }
        cur = doc.nodes.get(id.0).and_then(|n| n.parent);
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn collect_inline_atoms(
    ctx: &mut LayoutSession<'_, '_>,
    items: &[FlowItem],
    inherited_style_node: NodeId,
    inherited_style: &ComputedStyle,
    inherited_shift: f32,
    inline_bg: Option<[u8; 4]>,
    containing_w: f32,
    pos_cb: Rect,
    blocked_text_props: u16,
    out: &mut Vec<InlineAtom>,
) {
    if ctx.depth >= 256 || ferrum_platform::stack_is_low() {
        return;
    }
    ctx.depth += 1;
    for &item in items {
        let nid = match item {
            FlowItem::Pseudo { owner, before } => {
                if let Some(mut ost) = ctx.styles.get(&owner).cloned() {
                    apply_active_bidi_override(
                        ctx.styles,
                        ctx.doc,
                        Some(owner),
                        inherited_style_node,
                        inherited_style,
                        &mut ost,
                    );
                    let mut owner_blocked = blocked_text_props;
                    let mut cur = Some(owner);
                    let mut steps = 0usize;
                    while let Some(anc) = cur {
                        if anc == inherited_style_node || steps > 64 {
                            break;
                        }
                        if let Some(st) = ctx.styles.get(&anc) {
                            owner_blocked |= st.own_text_props;
                        }
                        cur = ctx.doc.nodes.get(anc.0).and_then(|n| n.parent);
                        steps += 1;
                    }
                    generated::append(
                        ctx,
                        owner,
                        &ost,
                        before,
                        inline_bg,
                        containing_w,
                        pos_cb,
                        owner_blocked,
                        out,
                    );
                }
                continue;
            }
            FlowItem::Node(id) => id,
        };
        match &ctx.doc.nodes[nid.0].kind {
            NodeKind::Text(raw_text) => {
                let owner_id = text_style_owner(ctx.doc, ctx.styles, nid, inherited_style_node);
                let (eff_node, mut eff_style, no_inline_box) = if owner_id != inherited_style_node
                    && let Some(ost) = ctx.styles.get(&owner_id)
                {
                    let nib = ost.display == Display::Contents
                        && !inherited_style.has_normal_line_height();
                    (owner_id, ost.clone(), nib)
                } else {
                    (inherited_style_node, inherited_style.clone(), false)
                };
                apply_active_bidi_override(
                    ctx.styles,
                    ctx.doc,
                    Some(eff_node),
                    inherited_style_node,
                    inherited_style,
                    &mut eff_style,
                );
                if eff_style.has_normal_line_height()
                    && text_in_button_chain(ctx.doc, ctx.styles, nid)
                {
                    eff_style.line_height = form_control_line_height(eff_style.font_size);
                }
                // Accumulate explicit text property declarations from any flattened
                // `display: contents` ancestors between this text node and `inherited_style_node`.
                let mut text_blocked = blocked_text_props;
                let mut cur = ctx.doc.nodes.get(nid.0).and_then(|n| n.parent);
                let mut steps = 0usize;
                while let Some(anc) = cur {
                    if anc == inherited_style_node || steps > 64 {
                        break;
                    }
                    if let Some(ost) = ctx.styles.get(&anc) {
                        text_blocked |= ost.own_text_props;
                    }
                    cur = ctx.doc.nodes.get(anc.0).and_then(|n| n.parent);
                    steps += 1;
                }
                let asc = Strut::new(ctx.fonts, &eff_style).baseline;
                let sp_w = ctx.fonts.measure_style(" ", &eff_style);

                if matches!(eff_style.white_space, WhiteSpace::Pre | WhiteSpace::PreWrap) {
                    for (li, line_str) in raw_text.split('\n').enumerate() {
                        if li > 0 {
                            out.push(InlineAtom::LineBreak);
                        }
                        let clean = line_str.trim_end_matches('\r').replace('\t', "    ");
                        if !clean.is_empty() {
                            if eff_style.white_space == WhiteSpace::Pre {
                                let text_owned =
                                    apply_text_transform(&clean, eff_style.text_transform)
                                        .into_owned();
                                let saved_raw = (eff_style.text_transform != TextTransform::None
                                    && text_owned != clean)
                                    .then_some(clean);
                                let w = if eff_style.unicode_bidi.is_override()
                                    && eff_style.direction_rtl
                                {
                                    ctx.fonts.measure_style(
                                        &reverse_rtl_override_clusters(&text_owned),
                                        &eff_style,
                                    )
                                } else {
                                    ctx.fonts.measure_style(&text_owned, &eff_style)
                                };
                                out.push(InlineAtom::Word {
                                    text_node: nid,
                                    style_node: eff_node,
                                    style: eff_style.clone(),
                                    text: text_owned,
                                    raw_text: saved_raw,
                                    width: w,
                                    ascent: asc,
                                    line_h: eff_style.line_height,
                                    leading_space: 0.0,
                                    break_before: false,
                                    vertical_shift: inherited_shift,
                                    inline_bg,
                                    no_inline_box,
                                    first_line_blocked: text_blocked,
                                });
                            } else {
                                push_wrappable_words(
                                    ctx,
                                    &clean,
                                    nid,
                                    eff_node,
                                    &eff_style,
                                    asc,
                                    sp_w,
                                    inherited_shift,
                                    inline_bg,
                                    containing_w,
                                    no_inline_box,
                                    text_blocked,
                                    out,
                                );
                            }
                        }
                    }
                } else {
                    push_wrappable_words(
                        ctx,
                        raw_text,
                        nid,
                        eff_node,
                        &eff_style,
                        asc,
                        sp_w,
                        inherited_shift,
                        inline_bg,
                        containing_w,
                        no_inline_box,
                        text_blocked,
                        out,
                    );
                }
            }
            NodeKind::Element(el) => {
                let Some(mut cst) = ctx.styles.get(&nid).cloned() else {
                    if el.tag_name == "br" {
                        out.push(InlineAtom::LineBreak);
                    }
                    continue;
                };
                if cst.display == Display::None
                    || (cst.display == Display::Contents && contents_acts_as_none(ctx.doc, nid))
                {
                    continue;
                }
                if el.tag_name == "br" {
                    out.push(InlineAtom::LineBreak);
                    continue;
                }
                if cst.display == Display::Contents {
                    apply_active_bidi_override(
                        ctx.styles,
                        ctx.doc,
                        ctx.doc.nodes.get(nid.0).and_then(|n| n.parent),
                        inherited_style_node,
                        inherited_style,
                        &mut cst,
                    );
                    let next_blocked = blocked_text_props | cst.own_text_props;
                    generated::append(
                        ctx,
                        nid,
                        &cst,
                        true,
                        inline_bg,
                        containing_w,
                        pos_cb,
                        next_blocked,
                        out,
                    );
                    let kids: Vec<FlowItem> = ctx
                        .doc
                        .flat_children(nid)
                        .into_iter()
                        .map(FlowItem::Node)
                        .collect();
                    collect_inline_atoms(
                        ctx,
                        &kids,
                        inherited_style_node,
                        inherited_style,
                        inherited_shift,
                        inline_bg,
                        containing_w,
                        pos_cb,
                        next_blocked,
                        out,
                    );
                    generated::append(
                        ctx,
                        nid,
                        &cst,
                        false,
                        inline_bg,
                        containing_w,
                        pos_cb,
                        next_blocked,
                        out,
                    );
                    continue;
                }
                if is_out_of_flow(&cst) {
                    if needs_inline_position(&cst)
                        || (cst.top.is_auto() && cst.bottom.is_auto())
                    {
                        out.push(InlineAtom::Anchor(InlineAnchor::Positioned(nid)));
                    }
                    continue;
                }
                if cst.float != FloatMode::None {
                    continue;
                }

                let used_disp = used_display(ctx.doc, nid, &cst);
                if used_disp == Display::None {
                    continue;
                }
                if used_disp != cst.display {
                    cst.display = used_disp;
                }

                if is_replaced_or_atomic_inline(ctx, nid)
                    || !matches!(cst.display, Display::Inline | Display::Ruby | Display::RubyBase | Display::RubyText)
                {
                    let outer_owner = text_style_owner(ctx.doc, ctx.styles, nid, inherited_style_node);
                    let outer_ws = ctx
                        .styles
                        .get(&outer_owner)
                        .map_or(inherited_style.white_space, |s| s.white_space);
                    let fit = if cst.width.is_auto() && !cst.width_intrinsic.is_intrinsic() {
                        Some(measure_intrinsic_width(ctx, nid).min(containing_w))
                    } else {
                        None
                    };
                    let mut abox = LayoutNode::new(Some(nid), cst);
                    layout_box_internal(ctx, &mut abox, 0.0, 0.0, containing_w, pos_cb, fit);
                    out.push(InlineAtom::AtomicBox { node: abox, outer_ws });
                    continue;
                }

                // CSS Writing Modes 3 §§2.1–2.2: `bidi-override` orders participating inline
                // descendants sequentially according to the override's direction (even if a
                // `unicode-bidi: normal` descendant specifies `direction`), while atomic inlines
                // above establish independent formatting contexts.
                apply_active_bidi_override(
                    ctx.styles,
                    ctx.doc,
                    ctx.doc.nodes.get(nid.0).and_then(|n| n.parent),
                    inherited_style_node,
                    inherited_style,
                    &mut cst,
                );

                if cst.position == Position::Relative {
                    ctx.inline_insets = true;
                    ctx.inline_relative_seen = ctx.inline_relative_seen.wrapping_add(1);
                }
                let container = cst.position != Position::Static || cst.establishes_containing_block();
                let kids: Vec<FlowItem> = ctx
                    .doc
                    .flat_children(nid)
                    .into_iter()
                    .map(FlowItem::Node)
                    .collect();
                if kids.is_empty() && cst.before_block.is_none() && cst.after_block.is_none() {
                    let (padding, border, margin) = resolve_edges(&cst, containing_w);
                    if padding.horizontal() > 0. || border.horizontal() > 0.
                        || margin.left != 0. || margin.right != 0.
                    {
                        // Horizontal decoration creates a non-empty line even
                        // when the inline has no text. Its width property is
                        // still ignored and the line uses the font baseline.
                        let mut inline = LayoutNode::new(Some(nid), cst.clone());
                        inline.dims.border = border;
                        inline.dims.padding = padding;
                        inline.dims.margin.left = margin.left;
                        inline.dims.margin.right = margin.right;
                        inline.dims.content.x = margin.left + padding.left + border.left;
                        inline.dims.content.y = padding.top + border.top;
                        inline.dims.content.height =
                            (cst.line_height - padding.vertical() - border.vertical()).max(0.);
                        let outer_owner = text_style_owner(ctx.doc, ctx.styles, nid, inherited_style_node);
                        let outer_ws = ctx
                            .styles
                            .get(&outer_owner)
                            .map_or(inherited_style.white_space, |s| s.white_space);
                        inline.last_baseline = Some(Strut::new(ctx.fonts, &cst).baseline - inline.dims.content.y);
                        out.push(InlineAtom::AtomicBox {
                            node: inline,
                            outer_ws,
                        });
                    } else {
                        // Retain geometry for DOM anchors and scrollIntoView
                        // without inserting a line, a space or a break.
                        out.push(InlineAtom::Anchor(InlineAnchor::Empty(nid)));
                    }
                    continue;
                }
                if container {
                    out.push(InlineAtom::Anchor(InlineAnchor::Start(nid)));
                }
                out.push(InlineAtom::Anchor(InlineAnchor::BoundsStart(nid)));
                let child_bg = if cst.background_color.a > 0 {
                    Some(cst.background_color.to_rgba_array())
                } else {
                    inline_bg
                };

                let extra_left = (cst.margin_left.resolve_or(containing_w, 0.0).max(0.0)
                    + cst.padding_left.resolve_or(containing_w, 0.0).max(0.0))
                .min(200.0);
                let extra_right = (cst.margin_right.resolve_or(containing_w, 0.0).max(0.0)
                    + cst.padding_right.resolve_or(containing_w, 0.0).max(0.0))
                .min(200.0);
                if extra_left > 0.5 && !out.is_empty() {
                    out.push(InlineAtom::Word {
                        text_node: nid,
                        style_node: nid,
                        style: cst.clone(),
                        text: String::new(),
                        raw_text: None,
                        width: extra_left,
                        ascent: 0.0,
                        line_h: 0.0,
                        leading_space: 0.0,
                        break_before: false,
                        vertical_shift: 0.0,
                        inline_bg: None,
                        no_inline_box: false,
                        first_line_blocked: 0,
                    });
                }

                let next_blocked = blocked_text_props | cst.own_text_props;
                let child_shift = inherited_shift
                    + vertical_align_shift(
                        &cst.vertical_align,
                        inherited_style.font_size,
                        cst.line_height,
                    );
                generated::append(
                    ctx,
                    nid,
                    &cst,
                    true,
                    child_bg,
                    containing_w,
                    pos_cb,
                    next_blocked,
                    out,
                );
                collect_inline_atoms(
                    ctx,
                    &kids,
                    nid,
                    &cst,
                    child_shift,
                    child_bg,
                    containing_w,
                    pos_cb,
                    next_blocked,
                    out,
                );
                generated::append(
                    ctx,
                    nid,
                    &cst,
                    false,
                    child_bg,
                    containing_w,
                    pos_cb,
                    next_blocked,
                    out,
                );
                out.push(InlineAtom::Anchor(InlineAnchor::BoundsEnd(nid)));
                if container {
                    out.push(InlineAtom::Anchor(InlineAnchor::End(nid)));
                }
                if extra_right > 0.5 {
                    out.push(InlineAtom::Word {
                        text_node: nid,
                        style_node: nid,
                        style: cst.clone(),
                        text: String::new(),
                        raw_text: None,
                        width: extra_right,
                        ascent: 0.0,
                        line_h: 0.0,
                        leading_space: 0.0,
                        break_before: false,
                        vertical_shift: 0.0,
                        inline_bg: None,
                        no_inline_box: false,
                        first_line_blocked: 0,
                    });
                }
            }
            _ => {}
        }
    }
    ctx.depth -= 1;
}

#[inline]
fn is_cjk_breakable(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2E80..=0x2FFF
            | 0x3040..=0x30FF
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF65..=0xFF9F
            | 0x20000..=0x2FFFF
    )
}

#[inline]
fn is_thai_char(ch: char) -> bool {
    matches!(ch as u32, 0x0E00..=0x0E7F)
}

#[inline]
fn is_thai_leading_vowel(ch: char) -> bool {
    matches!(ch as u32, 0x0E40..=0x0E44)
}

#[inline]
fn is_no_break_before(ch: char) -> bool {
    matches!(
        ch,
        '。' | '、' | '，' | '．' | '：' | '；' | '！' | '？'
            | '）' | '」' | '』' | '】' | '》' | '〉' | '〕' | '］' | '｝'
            | '・' | 'ー' | '々' | 'ゝ' | 'ゞ' | 'ヽ' | 'ヾ'
            | 'ぁ' | 'ぃ' | 'ぅ' | 'ぇ' | 'ぉ' | 'っ' | 'ゃ' | 'ゅ' | 'ょ' | 'ゎ'
            | 'ァ' | 'ィ' | 'ゥ' | 'ェ' | 'ォ' | 'ッ' | 'ャ' | 'ュ' | 'ョ' | 'ヮ' | 'ヶ'
            | '.' | ',' | ':' | ';' | '!' | '?' | ')' | ']' | '}' | '…' | 'ๆ' | 'ฯ'
    )
}

#[inline]
fn is_no_break_after(ch: char) -> bool {
    matches!(
        ch,
        '（' | '「' | '『' | '【' | '《' | '〈' | '〔' | '［' | '｛' | '(' | '[' | '{'
    )
}

#[inline]
fn is_nonbreaking_glue(ch: char) -> bool {
    matches!(
        ch,
        '\u{00A0}' // NO-BREAK SPACE
            | '\u{2011}' // NON-BREAKING HYPHEN
            | '\u{202F}' // NARROW NO-BREAK SPACE
            | '\u{2060}' // WORD JOINER
            | '\u{200D}' // ZERO WIDTH JOINER
            | '\u{FEFF}' // ZERO WIDTH NO-BREAK SPACE
    )
}

/// Splits a whitespace-delimited token into line-breakable units for CJK
/// (per-ideograph/kana with kinsoku punctuation rules) and Thai (per Unicode
/// extended grapheme cluster, keeping leading vowels attached to their base).
/// Non-CJK/non-Thai tokens pass through intact as a single unit.
#[cfg(test)]
pub(super) fn split_breakable_units(word: &str) -> Vec<&str> {
    if !word.chars().any(|c| is_cjk_breakable(c) || is_thai_char(c)) {
        return vec![word];
    }
    let bounds: Vec<usize> = ferrum_render::text::grapheme_boundaries(word).collect();
    if bounds.len() <= 2 {
        return vec![word];
    }
    let mut units = Vec::with_capacity(bounds.len());
    let mut start = bounds[0];
    for idx in 1..bounds.len() - 1 {
        let prev_slice = &word[bounds[idx - 1]..bounds[idx]];
        let next_slice = &word[bounds[idx]..bounds[idx + 1]];
        let Some(p) = prev_slice.chars().next() else {
            continue;
        };
        let Some(n) = next_slice.chars().next() else {
            continue;
        };
        let break_here = !prev_slice.chars().any(is_nonbreaking_glue)
            && !next_slice.chars().any(is_nonbreaking_glue)
            && !is_no_break_after(p)
            && !is_thai_leading_vowel(p)
            && !is_no_break_before(n)
            && (is_cjk_breakable(p)
                || is_cjk_breakable(n)
                || is_thai_char(p)
                || is_thai_char(n));
        if break_here {
            units.push(&word[start..bounds[idx]]);
            start = bounds[idx];
        }
    }
    if start < word.len() {
        units.push(&word[start..]);
    }
    units
}

/// Splits a token using the element's `word-break`, `overflow-wrap`,
/// `hyphens` and `line-break` computed values. `for_min_content` omits the
/// line-breaking-only `overflow-wrap: break-word` / `word-break: break-word`
/// allowance so min-content sizing stays unchanged by those values.
fn split_breakable_units_styled<'a>(
    word: &'a str,
    style: &ComputedStyle,
    for_min_content: bool,
) -> Vec<&'a str> {
    let break_anywhere = style.line_break == LineBreak::Anywhere
        || style.word_break == WordBreak::BreakAll
        || (for_min_content && style.overflow_wrap == OverflowWrap::Anywhere);
    let hyphen_enabled = style.hyphens != Hyphens::None;
    if !break_anywhere
        && !word.chars().any(|c| {
            matches!(c, '-' | '\u{2010}')
                || (hyphen_enabled && c == '\u{00AD}')
                || is_cjk_breakable(c)
                || is_thai_char(c)
        })
    {
        return vec![word];
    }
    let bounds: Vec<usize> = ferrum_render::text::grapheme_boundaries(word).collect();
    if bounds.len() <= 2 {
        return vec![word];
    }
    let keep_all = style.word_break == WordBreak::KeepAll;
    let loose = style.line_break == LineBreak::Loose;
    let mut units = Vec::with_capacity(bounds.len());
    let mut start = 0usize;
    for idx in 1..bounds.len() - 1 {
        let prev = &word[bounds[idx - 1]..bounds[idx]];
        let next = &word[bounds[idx]..bounds[idx + 1]];
        if prev.chars().any(is_nonbreaking_glue) || next.chars().any(is_nonbreaking_glue) {
            continue;
        }
        let p = prev.chars().next_back().unwrap_or(' ');
        let n = next.chars().next().unwrap_or(' ');
        let break_here = if break_anywhere {
            true
        } else if matches!(p, '-' | '\u{2010}') || (hyphen_enabled && p == '\u{00AD}') {
            true
        } else {
            let cjk_or_thai =
                is_cjk_breakable(p) || is_cjk_breakable(n) || is_thai_char(p) || is_thai_char(n);
            if !cjk_or_thai {
                false
            } else if is_thai_char(p) || is_thai_char(n) {
                !is_thai_leading_vowel(p)
                    && (loose || (!is_no_break_after(p) && !is_no_break_before(n)))
            } else if keep_all {
                false
            } else {
                loose || (!is_no_break_after(p) && !is_no_break_before(n))
            }
        };
        if break_here {
            units.push(&word[start..bounds[idx]]);
            start = bounds[idx];
        }
    }
    if start < word.len() {
        units.push(&word[start..]);
    }
    if units.is_empty() { vec![word] } else { units }
}

pub(super) fn min_content_text_width(
    fonts: &mut FontSystem,
    text: &str,
    style: &ComputedStyle,
) -> f32 {
    let mut max_w = 0.0f32;
    let nowrap = style.white_space == WhiteSpace::Nowrap;
    for word in text.split_ascii_whitespace() {
        if nowrap {
            max_w = max_w.max(fonts.measure_style(word, style));
        } else {
            for unit in split_breakable_units_styled(word, style, true) {
                let clean = unit.contains('\u{00AD}');
                let measure = if clean {
                    let stripped = unit.replace('\u{00AD}', "");
                    fonts.measure_style(&stripped, style)
                } else {
                    fonts.measure_style(unit, style)
                };
                max_w = max_w.max(measure);
            }
        }
    }
    max_w
}

fn reverse_rtl_override_clusters(s: &str) -> String {
    let shaped = ferrum_render::text::shape_arabic_logical_str(s);
    let s = shaped.as_str();
    let mirror = |ch: char| -> char {
        match ch {
            '(' => ')',
            ')' => '(',
            '[' => ']',
            ']' => '[',
            '{' => '}',
            '}' => '{',
            '<' => '>',
            '>' => '<',
            other => other,
        }
    };
    let bounds: Vec<usize> = ferrum_render::text::grapheme_boundaries(s).collect();
    if bounds.len() <= 2 {
        return s.chars().map(mirror).collect();
    }
    let mut out = String::with_capacity(s.len());
    for win in bounds.windows(2).rev() {
        let cluster = &s[win[0]..win[1]];
        let mut chars = cluster.chars();
        if let Some(first) = chars.next() {
            if chars.as_str().is_empty() {
                out.push(mirror(first));
            } else {
                out.push_str(cluster);
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
/// Upward baseline shift contributed by a `vertical-align` value on an inline
/// box whose parent inline/block font size is `parent_font_size`. Blink raises
/// super by parent-size/3 + 1px and lowers sub by parent-size/5 + 1px; measured
/// against Chrome 159 (constant across font families and child font sizes).
fn vertical_align_shift(
    align: &VerticalAlign,
    parent_font_size: f32,
    own_line_height: f32,
) -> f32 {
    match align {
        VerticalAlign::Super => parent_font_size / 3.0 + 1.0,
        VerticalAlign::Sub => -(parent_font_size / 5.0 + 1.0),
        VerticalAlign::Offset(v) => v.resolve_or(own_line_height, 0.0),
        _ => 0.0,
    }
}

fn push_wrappable_words(
    ctx: &mut LayoutContext<'_>,
    raw: &str,
    text_node: NodeId,
    style_node: NodeId,
    st: &ComputedStyle,
    asc: f32,
    sp_w: f32,
    vertical_shift: f32,
    inline_bg: Option<[u8; 4]>,
    _max_line_w: f32,
    no_inline_box: bool,
    first_line_blocked: u16,
    out: &mut Vec<InlineAtom>,
) {
    let starts_with_ws = raw.starts_with(is_css_collapsible_ws);
    let ends_with_ws = raw.ends_with(is_css_collapsible_ws);
    let words: Vec<&str> = raw
        .split(is_css_collapsible_ws)
        .filter(|w| !w.is_empty())
        .collect();

    if words.is_empty() {
        // Preserve inter-element whitespace node (e.g. `<b>Hacker News</b> <span>new</span>`)
        if !raw.is_empty() && !out.is_empty() {
            out.push(InlineAtom::Word {
                text_node,
                style_node,
                style: st.clone(),
                text: String::new(),
                raw_text: None,
                width: 0.0,
                ascent: asc,
                line_h: st.line_height,
                leading_space: sp_w,
                break_before: false,
                vertical_shift,
                inline_bg: None,
                no_inline_box,
                first_line_blocked,
            });
        }
        return;
    }

    let allow_wrap = st.white_space != WhiteSpace::Nowrap;
    for (idx, word) in words.iter().enumerate() {
        let word_lead = if idx > 0 || (starts_with_ws && !out.is_empty()) {
            sp_w
        } else {
            0.0
        };
        let units = if allow_wrap {
            split_breakable_units_styled(word, st, false)
        } else {
            vec![*word]
        };

        let rtl_override = st.unicode_bidi.is_override() && st.direction_rtl;
        for (u_idx, raw_unit) in units.into_iter().enumerate() {
            let lead = if u_idx == 0 { word_lead } else { 0.0 };
            let clean_buf = raw_unit
                .contains('\u{00AD}')
                .then(|| raw_unit.replace('\u{00AD}', ""));
            let raw_source = clean_buf.as_deref().unwrap_or(raw_unit);
            if raw_source.is_empty() {
                continue;
            }
            let transformed = apply_text_transform(raw_source, st.text_transform);
            let unit = transformed.as_ref();
            let w = if rtl_override {
                ctx.fonts.measure_style(&reverse_rtl_override_clusters(unit), st)
            } else {
                ctx.fonts.measure_style(unit, st)
            };
            let saved_raw = (st.text_transform != TextTransform::None && unit != raw_source)
                .then(|| raw_source.to_owned());
            out.push(InlineAtom::Word {
                text_node,
                style_node,
                style: st.clone(),
                text: unit.to_owned(),
                raw_text: saved_raw,
                width: w,
                ascent: asc,
                line_h: st.line_height,
                leading_space: lead,
                break_before: allow_wrap && (u_idx > 0 || lead > 0.0),
                vertical_shift,
                inline_bg,
                no_inline_box,
                first_line_blocked,
            });
        }
    }

    if ends_with_ws {
        // Attach trailing space hint if followed immediately by another inline atom
        out.push(InlineAtom::Word {
            text_node,
            style_node,
            style: st.clone(),
            text: String::new(),
            raw_text: None,
            width: 0.0,
            ascent: asc,
            line_h: st.line_height,
            leading_space: sp_w,
            break_before: false,
            vertical_shift,
            inline_bg: None,
            no_inline_box,
            first_line_blocked,
        });
    }
}

/// Total width of each unbreakable inline word group, keyed by the atom that
/// starts the group (its first break opportunity). Empty whitespace atoms and
/// atomic inline boxes terminate a word group.
fn inline_group_widths(atoms: &[InlineAtom]) -> Vec<f32> {
    let no_soft_wrap = |ws: WhiteSpace| matches!(ws, WhiteSpace::Nowrap | WhiteSpace::Pre);
    let mut widths = vec![0.0f32; atoms.len()];
    let n = atoms.len();
    let mut i = 0usize;
    while i < n {
        match &atoms[i] {
            InlineAtom::Anchor(_) | InlineAtom::LineBreak | InlineAtom::AtomicBox { .. } => {
                i += 1;
                continue;
            }
            InlineAtom::Word { text, .. } if text.is_empty() => {
                i += 1;
                continue;
            }
            _ => {}
        }
        let mut total = 0.0f32;
        let mut pending = 0.0f32;
        let mut first = true;
        let mut j = i;
        while j < n {
            match &atoms[j] {
                InlineAtom::Anchor(_) => j += 1,
                InlineAtom::LineBreak | InlineAtom::AtomicBox { .. } => break,
                InlineAtom::Word { text, width, leading_space, style, break_before, .. } => {
                    if text.is_empty() {
                        if !no_soft_wrap(style.white_space) {
                            break;
                        }
                        pending = pending.max(leading_space + width);
                        j += 1;
                        continue;
                    }
                    if !first && *break_before {
                        break;
                    }
                    if first {
                        total = *width;
                        first = false;
                    } else {
                        total += pending.max(*leading_space) + *width;
                    }
                    pending = 0.0;
                    j += 1;
                }
            }
        }
        widths[i] = total;
        i = if j > i { j } else { i + 1 };
    }
    widths
}

fn measure_flow_items_intrinsic_width(
    ctx: &mut LayoutSession<'_, '_>,
    items: &[FlowItem],
    fallback_style: &ComputedStyle,
) -> f32 {
    let mut sum = 0.0f32;
    let mut pending = 0.0f32;
    for &item in items {
        match item {
            FlowItem::Pseudo { owner, before } => {
                if let Some(ost) = ctx.styles.get(&owner).cloned()
                    && let Some((pst, ptext)) = generated::part(&ost, before)
                {
                    let mut lead = 0.0;
                    generated::intrinsic_pseudo(ctx.fonts, pst, ptext, false, &mut sum, &mut lead, &mut pending);
                }
            }
            FlowItem::Node(id) => {
                if let NodeKind::Text(t) = &ctx.doc.nodes[id.0].kind {
                    let owner = text_style_owner(ctx.doc, ctx.styles, id, NodeId(0));
                    let st = ctx.styles.get(&owner).unwrap_or(fallback_style);
                    let collapsed = collapse_whitespace(t);
                    let lead = t.starts_with(is_css_collapsible_ws);
                    let trail = t.ends_with(is_css_collapsible_ws);
                    let sp = ctx.fonts.measure_style(" ", st);
                    if !collapsed.is_empty() {
                        let tx = apply_text_transform(&collapsed, st.text_transform);
                        if sum > 0.0 && (pending > 0.0 || lead) {
                            sum += pending.max(if lead { sp } else { 0.0 });
                        }
                        sum += ctx.fonts.measure_style(&tx, st);
                        pending = if trail { sp } else { 0.0 };
                    } else if !t.is_empty() && sum > 0.0 {
                        pending = pending.max(sp);
                    }
                }
            }
        }
    }
    sum
}

fn layout_inline_run_group(
    ctx: &mut LayoutSession<'_, '_>,
    parent: &mut LayoutNode,
    items: &[NodeId],
    start_x: f32,
    start_y: f32,
    avail_w: f32,
    pos_cb: Rect,
) -> f32 {
    let flow_items: Vec<FlowItem> = items.iter().copied().map(FlowItem::Node).collect();
    layout_inline_flow_items(ctx, parent, &flow_items, start_x, start_y, avail_w, pos_cb, false, false)
}

#[allow(clippy::too_many_arguments)]
fn layout_inline_flow_items(
    ctx: &mut LayoutSession<'_, '_>,
    parent: &mut LayoutNode,
    items: &[FlowItem],
    start_x: f32,
    start_y: f32,
    avail_w: f32,
    pos_cb: Rect,
    before: bool,
    after: bool,
) -> f32 {
    layout_inline_flow_items_ex(
        ctx, parent, items, start_x, start_y, avail_w, pos_cb, before, after, None,
    )
}

#[allow(clippy::too_many_arguments)]
fn layout_inline_flow_items_ex(
    ctx: &mut LayoutSession<'_, '_>,
    parent: &mut LayoutNode,
    items: &[FlowItem],
    start_x: f32,
    start_y: f32,
    avail_w: f32,
    pos_cb: Rect,
    before: bool,
    after: bool,
    typo: Option<&TypoPropagation>,
) -> f32 {
    let parent_dom = parent.dom_node.unwrap_or(NodeId(0));
    let columns = multicol::Columns::new(parent, avail_w, pos_cb.height);
    let avail_w = columns.map_or(avail_w, |columns| columns.width);
    let mut atoms = Vec::new();
    if before {
        generated::append(
            ctx,
            parent_dom,
            &parent.style,
            true,
            None,
            avail_w,
            pos_cb,
            0,
            &mut atoms,
        );
    }
    let relative_seen = ctx.inline_relative_seen;
    collect_inline_atoms(
        ctx,
        items,
        parent_dom,
        &parent.style,
        0.0,
        None,
        avail_w,
        pos_cb,
        0,
        &mut atoms,
    );
    if ctx.inline_relative_seen != relative_seen {
        parent.has_inline_relative = true;
    }
    if after {
        generated::append(
            ctx,
            parent_dom,
            &parent.style,
            false,
            None,
            avail_w,
            pos_cb,
            0,
            &mut atoms,
        );
    }
    layout_inline_atoms_ex(
        ctx,
        parent,
        parent_dom,
        atoms,
        start_x,
        start_y,
        avail_w,
        pos_cb,
        columns,
        typo,
    )
}

#[allow(clippy::too_many_arguments)]
fn layout_inline_atoms(
    ctx: &mut LayoutSession<'_, '_>,
    parent: &mut LayoutNode,
    parent_dom: NodeId,
    atoms: Vec<InlineAtom>,
    start_x: f32,
    start_y: f32,
    avail_w: f32,
    columns: Option<multicol::Columns>,
) -> f32 {
    let pos_cb = parent.dims.content;
    layout_inline_atoms_ex(
        ctx, parent, parent_dom, atoms, start_x, start_y, avail_w, pos_cb, columns, None,
    )
}

/// Pick the narrowest wrap limit which still fits the original number of
/// lines. Only the break opportunities change, not the formatting box used
/// for alignment or positioning. Avoid additional shaping and layout passes.
fn balanced_wrap_limit(atoms: &[InlineAtom], available: f32) -> f32 {
    if atoms.len() > 1024 || available <= 0.0 {
        return available;
    }
    let mut runs = Vec::with_capacity(atoms.len());
    let mut space = 0.0f32;
    for atom in atoms {
        let width = match atom {
            InlineAtom::Word { text, width, leading_space, style, .. }
                if style.white_space == WhiteSpace::Normal => {
                    if text.is_empty() {
                        space = space.max(leading_space + width);
                        continue;
                    }
                    space = space.max(*leading_space);
                    *width
                }
            InlineAtom::AtomicBox { node, outer_ws: WhiteSpace::Normal } => {
                node.dims.margin_box().width
            }
            InlineAtom::Anchor(_) => continue,
            // A forced break or a no-wrap span needs independent segments.
            _ => return available,
        };
        if width < 0.0 || width > available {
            return available;
        }
        runs.push((space, width));
        space = 0.0;
    }
    let count = |limit: f32| {
        let mut lines = 1;
        let mut used = 0.0;
        for (i, &(gap, width)) in runs.iter().enumerate() {
            let next = used + (if i == 0 { 0.0 } else { gap }) + width;
            if i > 0 && next > limit + 0.5 {
                lines += 1;
                used = width;
            } else {
                used = next;
            }
        }
        lines
    };
    let lines = count(available);
    if !(2..=6).contains(&lines) {
        return available;
    }
    let mut min = runs.iter().map(|&(_, w)| w).fold(0.0, f32::max);
    let mut max = available;
    for _ in 0..20 {
        if max - min < 0.05 {
            break;
        }
        let mid = (min + max) * 0.5;
        if count(mid) > lines {
            min = mid;
        } else {
            max = mid;
        }
    }
    max
}

#[allow(clippy::too_many_arguments)]
fn layout_inline_atoms_ex(
    ctx: &mut LayoutSession<'_, '_>,
    parent: &mut LayoutNode,
    parent_dom: NodeId,
    atoms: Vec<InlineAtom>,
    start_x: f32,
    start_y: f32,
    avail_w: f32,
    pos_cb: Rect,
    columns: Option<multicol::Columns>,
    typo: Option<&TypoPropagation>,
) -> f32 {
    if atoms.is_empty() {
        return 0.0;
    }

    struct PlacedItem {
        x_rel: f32,
        vertical: Placement,
        atom: InlineAtom,
        space_before: bool,
        rtl_level: bool,
        has_typographic_pseudo: bool,
    }

    let align = parent.style.text_align.physical(parent.style.direction_rtl);

    // Floats shorten only the lines that overlap their margin box. Re-evaluate
    // the available interval after each line, including explicit line breaks
    // and floated `::first-letter` drop caps placed during line 0.
    let mut floats: Vec<(FloatMode, Rect)> = ctx.outer_floats.clone();
    floats.extend(
        parent.children.iter()
            .filter(|n| n.style.float != FloatMode::None)
            .map(|n| (n.style.float, n.dims.margin_box())),
    );
    floats.retain(|(_, r)| r.bottom() > start_y);
    let float_band = |floats: &[(FloatMode, Rect)], mut y: f32, min_width: f32| {
        loop {
            let (mut x, mut end, mut bottom) = (start_x, start_x + avail_w, f32::INFINITY);
            for &(side, r) in floats {
                if r.y > y + 0.01 || r.bottom() <= y + 0.01 { continue; }
                if side == FloatMode::Left {
                    x = x.max(r.x + r.width);
                } else {
                    end = end.min(r.x);
                }
                bottom = bottom.min(r.bottom());
            }
            let width = (end - x).max(0.0);
            if width + 0.5 >= min_width || !bottom.is_finite() {
                return (y, x, width);
            }
            y = bottom;
        }
    };
    struct Line {
        items: Vec<PlacedItem>,
        width: f32,
        ascent: f32,
        height: f32,
        area: (f32, f32, f32),
        bidi_reordered: bool,
        hard_break_after: bool,
    }
    // Apply `::first-line` and `::first-letter` typographic overrides during line
    // construction using explicit declaration provenance (`own_text_props` / `blocked`)
    // rather than computed-value equality so explicit descendant declarations matching
    // the originating block's value still take precedence over `::first-line`.
    let apply_typographic_pseudo =
        |fonts: &mut FontSystem,
         dst: &mut ComputedStyle,
         dst_bg: &mut Option<[u8; 4]>,
         base: &ComputedStyle,
         pseudo: &ComputedStyle,
         blocked: u16,
         is_first_line: bool| {
            use ferrum_css::style::text_prop_bits as tp;
            let p_own = pseudo.own_text_props;
            let mut font_changed = false;
            if (p_own & tp::COLOR) != 0 && (blocked & tp::COLOR) == 0 {
                dst.color = pseudo.color;
            }
            if pseudo.background_color != base.background_color
                && pseudo.background_color.a > 0
                && (!is_first_line || dst_bg.is_none())
            {
                *dst_bg = Some(pseudo.background_color.to_rgba_array());
            }
            if (p_own & tp::FONT_WEIGHT) != 0 && (blocked & tp::FONT_WEIGHT) == 0 {
                dst.font_weight = pseudo.font_weight;
                font_changed = true;
            }
            if (p_own & tp::FONT_STYLE) != 0 && (blocked & tp::FONT_STYLE) == 0 {
                dst.italic = pseudo.italic;
                font_changed = true;
            }
            if (p_own & tp::FONT_FAMILY) != 0 && (blocked & tp::FONT_FAMILY) == 0 {
                dst.font_family = pseudo.font_family.clone();
                font_changed = true;
            }
            if (p_own & tp::FONT_SIZE) != 0 && (blocked & tp::FONT_SIZE) == 0 {
                dst.font_size = pseudo.font_size;
                font_changed = true;
            }
            if (p_own & tp::LINE_HEIGHT) != 0 && (blocked & tp::LINE_HEIGHT) == 0 {
                dst.copy_line_height_from(pseudo);
                if dst.has_normal_line_height() {
                    dst.line_height = fonts.normal_line_height(
                        &dst.font_family,
                        dst.font_size,
                        dst.font_weight,
                        dst.italic,
                    );
                }
            } else if font_changed {
                if let Some(ratio) = dst.line_height_ratio() {
                    dst.line_height = dst.font_size * ratio;
                } else if dst.has_normal_line_height() {
                    dst.line_height = fonts.normal_line_height(
                        &dst.font_family,
                        dst.font_size,
                        dst.font_weight,
                        dst.italic,
                    );
                }
            }
            if (p_own & tp::TEXT_DECORATION) != 0 && (blocked & tp::TEXT_DECORATION) == 0 {
                dst.underline = pseudo.underline;
                dst.line_through = pseudo.line_through;
            }
            if (p_own & tp::LETTER_SPACING) != 0 && (blocked & tp::LETTER_SPACING) == 0 {
                dst.letter_spacing = pseudo.letter_spacing;
            }
            if (p_own & tp::VISIBILITY) != 0 && (blocked & tp::VISIBILITY) == 0 {
                dst.visibility_hidden = pseudo.visibility_hidden;
            }
        };
    let first_line_chain: &[InheritedTypoPseudo] = typo.map_or(&[], |t| &t.first_line);
    let first_letter_chain: &[InheritedTypoPseudo] = typo.map_or(&[], |t| &t.first_letter);
    let mut applied_first_letter = false;

    let wrap_limit = if parent.style.text_wrap_balance
        && parent.style.white_space == WhiteSpace::Normal
        && floats.is_empty() && columns.is_none()
        && first_line_chain.is_empty() && first_letter_chain.is_empty()
    {
        balanced_wrap_limit(&atoms, avail_w)
    } else {
        f32::INFINITY
    };

    // Width of the unbreakable inline group starting at each break opportunity.
    // Adjacent inline boxes without whitespace (e.g. "word<sup>[1]</sup>.")
    // cannot be split across lines, so the fit decision must consider the
    // whole group at its first breakable atom.
    let group_widths = inline_group_widths(&atoms);
    let mut area = float_band(&floats, start_y, 1.);
    let mut lines = Vec::new();
    let mut cur_line: Vec<PlacedItem> = Vec::new();
    // These markers have no width, baseline or break opportunity. Record
    // them separately so they cannot create a line or suppress whitespace.
    let mut anchors = Vec::new();
    let mut pen_x = 0.0f32;
    let mut pending_space = 0.0f32;
    let mut pending_space_wrappable = false;
    let mut had_break = false;
    let no_soft_wrap = |ws: WhiteSpace| matches!(ws, WhiteSpace::Nowrap | WhiteSpace::Pre);
    let strut = Strut::new(ctx.fonts, &parent.style);
    let first_line_strut = if first_line_chain.is_empty() {
        strut
    } else {
        let mut fl_strut_style = parent.style.clone();
        let mut unused_bg = None;
        for entry in first_line_chain {
            apply_typographic_pseudo(
                ctx.fonts,
                &mut fl_strut_style,
                &mut unused_bg,
                &entry.base,
                &entry.pseudo,
                entry.blocked,
                true,
            );
        }
        Strut::new(ctx.fonts, &fl_strut_style)
    };
    let mut metrics = first_line_strut.metrics();

    let finish_line = |floats: &[(FloatMode, Rect)],
                       lines: &mut Vec<Line>,
                       area: &mut (f32, f32, f32),
                       cur: &mut Vec<PlacedItem>,
                       pen_x: &mut f32,
                       pending_sp: &mut f32,
                       pending_sp_wrappable: &mut bool,
                       metrics: &mut line_box::Metrics,
                       hard_break_after: bool| {
        let (ascent, height) = metrics.finish();
        lines.push(Line {
            items: std::mem::take(cur),
            width: *pen_x,
            ascent,
            height,
            area: *area,
            bidi_reordered: false,
            hard_break_after,
        });
        *area = float_band(floats, area.0 + height, 1.);
        *pen_x = 0.0;
        *pending_sp = 0.0;
        *pending_sp_wrappable = false;
        *metrics = strut.metrics();
    };

    for (atom_idx, atom) in atoms.into_iter().enumerate() {
        match atom {
            InlineAtom::Anchor(anchor) => {
                anchors.push((
                    anchor,
                    lines.len(),
                    cur_line.len(),
                    pen_x + pending_space,
                    pending_space,
                    !cur_line.is_empty(),
                ));
            }
            InlineAtom::LineBreak => {
                finish_line(
                    &floats,
                    &mut lines,
                    &mut area,
                    &mut cur_line,
                    &mut pen_x,
                    &mut pending_space,
                    &mut pending_space_wrappable,
                    &mut metrics,
                    true,
                );
                had_break = true;
            }
            InlineAtom::Word {
                text_node,
                style_node,
                mut style,
                mut text,
                mut raw_text,
                mut width,
                mut ascent,
                mut line_h,
                leading_space,
                break_before,
                vertical_shift,
                mut inline_bg,
                no_inline_box,
                first_line_blocked,
            } => {
                if text.is_empty() {
                    if !cur_line.is_empty() {
                        pending_space = pending_space.max(leading_space + width);
                        if !no_soft_wrap(style.white_space) {
                            pending_space_wrappable = true;
                        }
                    }
                    continue;
                }
                let had_space = had_break || pending_space > 0.0 || leading_space > 0.0;
                had_break = false;
                let prev_is_nowrap = cur_line.last().is_some_and(|p| match &p.atom {
                    InlineAtom::Word { style: ps, .. } => no_soft_wrap(ps.white_space),
                    InlineAtom::AtomicBox { outer_ws, .. } => no_soft_wrap(*outer_ws),
                    _ => false,
                });
                let prev_is_atomic = cur_line.last().is_some_and(|p| {
                    matches!(&p.atom, InlineAtom::AtomicBox { .. })
                });
                let can_break_before = pending_space_wrappable || break_before || prev_is_atomic;
                let no_break_before =
                    !pending_space_wrappable && no_soft_wrap(style.white_space) && prev_is_nowrap;

                // Evaluate `::first-line` candidate metrics while still on line 0 so wrapping
                // decides using the actual first-line width and wrapped words revert to base style.
                let fl_cand = if lines.is_empty() && !first_line_chain.is_empty() {
                    use ferrum_css::style::text_prop_bits as tp;
                    let mut cs = style.clone();
                    let mut cbg = inline_bg;
                    let mut fl_tt: Option<TextTransform> = None;
                    for entry in first_line_chain {
                        let eff_blocked = entry.blocked | first_line_blocked;
                        apply_typographic_pseudo(
                            ctx.fonts,
                            &mut cs,
                            &mut cbg,
                            &entry.base,
                            &entry.pseudo,
                            eff_blocked,
                            true,
                        );
                        if (entry.pseudo.own_text_props & tp::TEXT_TRANSFORM) != 0
                            && (eff_blocked & tp::TEXT_TRANSFORM) == 0
                        {
                            fl_tt = Some(entry.pseudo.text_transform);
                        }
                    }
                    let ctext = if let Some(tt) = fl_tt {
                        cs.text_transform = tt;
                        let orig = raw_text.as_deref().unwrap_or(&text);
                        apply_text_transform(orig, tt).into_owned()
                    } else {
                        text.clone()
                    };
                    let cw_word = ctx.fonts.measure_style(&ctext, &cs);
                    let casc = Strut::new(ctx.fonts, &cs).baseline;
                    let clh = cs.line_height;
                    let clead = if leading_space > 0.0 {
                        ctx.fonts.measure_style(" ", &cs)
                    } else {
                        0.0
                    };
                    Some((cs, cbg, ctext, cw_word, casc, clh, clead))
                } else {
                    None
                };

                let (eff_lead, eff_w) = fl_cand
                    .as_ref()
                    .map_or((leading_space, width), |c| (c.6, c.3));
                let sp = if cur_line.is_empty() {
                    0.0
                } else {
                    pending_space.max(eff_lead)
                };
                let mut fl_applied = false;
                let group_w = if can_break_before && fl_cand.is_none() && first_letter_chain.is_empty() {
                    group_widths.get(atom_idx).copied().unwrap_or(eff_w).max(eff_w)
                } else {
                    eff_w
                };
                if can_break_before
                    && !no_break_before
                    && !cur_line.is_empty()
                    && pen_x + sp + group_w > area.2.min(wrap_limit) + 0.5
                {
                    finish_line(
                        &floats,
                        &mut lines,
                        &mut area,
                        &mut cur_line,
                        &mut pen_x,
                        &mut pending_space,
                        &mut pending_space_wrappable,
                        &mut metrics,
                        false,
                    );
                } else {
                    pen_x += sp;
                    if let Some((cs, cbg, ctext, cw_word, casc, clh, _)) = fl_cand {
                        if raw_text.is_none() && ctext != text {
                            raw_text = Some(text);
                        }
                        style = cs;
                        inline_bg = cbg;
                        text = ctext;
                        width = cw_word;
                        ascent = casc;
                        line_h = clh;
                        fl_applied = true;
                        ctx.has_typographic_pseudo_runs = true;
                    }
                }
                pending_space = 0.0;
                pending_space_wrappable = false;
                let active_strut = if lines.is_empty() { first_line_strut } else { strut };

                if lines.is_empty() && !applied_first_letter && !first_letter_chain.is_empty() {
                    use ferrum_css::style::text_prop_bits as tp;
                    applied_first_letter = true;
                    let orig_str = raw_text.as_deref().unwrap_or(&text);
                    if let Some(orig_split_at) = first_letter_end_offset(orig_str) {
                        // Map the original first-letter boundary through `style.text_transform`
                        // so expanding transforms (e.g. `ß` -> `SS`, `ﬃ` -> `FFI`) consume the
                        // entire transformed cluster instead of duplicating tail characters.
                        let split_at = if raw_text.is_some() {
                            let mapped = apply_text_transform(
                                &orig_str[..orig_split_at],
                                style.text_transform,
                            )
                            .len();
                            if mapped <= text.len() && text.is_char_boundary(mapped) {
                                mapped
                            } else {
                                first_letter_end_offset(&text).unwrap_or(text.len())
                            }
                        } else {
                            orig_split_at
                        };
                        let first_from_orig = &orig_str[..orig_split_at];
                        let first_from_text = &text[..split_at];
                        let float_idx = first_letter_chain
                            .iter()
                            .rposition(|e| e.pseudo.float != FloatMode::None);
                        if let Some(fidx) = float_idx {
                            // CSS Pseudo-Elements 4 §2.2 / CSS 2.1 §9.5: floated `::first-letter`
                            // forms an out-of-flow float box outside line 0's metrics, adding an
                            // exclusion band so line 0 and subsequent lines wrap alongside it.
                            let fl = &first_letter_chain[fidx].pseudo;
                            let mut float_style = fl.clone();
                            let combined_own: u16 = first_letter_chain
                                .iter()
                                .fold(0u16, |acc, e| acc | e.pseudo.own_text_props);
                            if (combined_own & tp::COLOR) == 0 {
                                float_style.color = style.color;
                            }
                            if (combined_own & tp::FONT_WEIGHT) == 0 {
                                float_style.font_weight = style.font_weight;
                            }
                            if (combined_own & tp::FONT_STYLE) == 0 {
                                float_style.italic = style.italic;
                            }
                            if (combined_own & tp::FONT_FAMILY) == 0 {
                                float_style.font_family = style.font_family.clone();
                            }
                            if (combined_own & tp::FONT_SIZE) == 0 {
                                float_style.font_size = style.font_size;
                            }
                            if (combined_own & tp::LINE_HEIGHT) == 0 {
                                float_style.copy_line_height_from(&style);
                                if float_style.has_normal_line_height() {
                                    float_style.line_height = ctx.fonts.normal_line_height(
                                        &float_style.font_family,
                                        float_style.font_size,
                                        float_style.font_weight,
                                        float_style.italic,
                                    );
                                }
                            }
                            if (combined_own & tp::LETTER_SPACING) == 0 {
                                float_style.letter_spacing = style.letter_spacing;
                            }
                            if (combined_own & tp::VISIBILITY) == 0 {
                                float_style.visibility_hidden = style.visibility_hidden;
                            }
                            if (combined_own & tp::TEXT_DECORATION) == 0 {
                                float_style.underline |= style.underline;
                                float_style.line_through |= style.line_through;
                            }
                            let mut unused_bg = None;
                            let mut fl_tt: Option<TextTransform> = None;
                            for entry in first_letter_chain {
                                apply_typographic_pseudo(
                                    ctx.fonts,
                                    &mut float_style,
                                    &mut unused_bg,
                                    &entry.base,
                                    &entry.pseudo,
                                    0,
                                    false,
                                );
                                if (entry.pseudo.own_text_props & tp::TEXT_TRANSFORM) != 0 {
                                    fl_tt = Some(entry.pseudo.text_transform);
                                }
                            }
                            let float_source = if let Some(tt) = fl_tt {
                                float_style.text_transform = tt;
                                first_from_orig
                            } else {
                                float_style.text_transform = TextTransform::None;
                                first_from_text
                            };
                            let (fpad, fbdr, fmar) = resolve_edges(&float_style, avail_w);
                            let f_vis = apply_text_transform(float_source, float_style.text_transform);
                            let f_text_w = ctx.fonts.measure_style(&f_vis, &float_style);
                            let f_edges = fpad.horizontal() + fbdr.horizontal() + fmar.horizontal();
                            let f_fit = if float_style.width.is_auto()
                                && !float_style.width_intrinsic.is_intrinsic()
                            {
                                Some(f_text_w + f_edges)
                            } else {
                                None
                            };
                            let mut fbox = generated::layout_block_pseudo(
                                ctx,
                                parent_dom,
                                None,
                                &float_style,
                                float_source,
                                start_x,
                                area.0,
                                avail_w,
                                pos_cb,
                                f_fit,
                            );
                            for r in &mut fbox.text_runs {
                                r.has_typographic_pseudo = true;
                            }
                            ctx.has_typographic_pseudo_runs = true;
                            let fmb = fbox.dims.margin_box();
                            let (fy, band_x, band_w) = float_band(&floats, area.0, fmb.width);
                            let target_x = if float_style.float == FloatMode::Left {
                                band_x
                            } else {
                                (band_x + band_w - fmb.width).max(band_x)
                            };
                            fbox.translate_subtree(target_x - fmb.x, fy - fmb.y);
                            let placed_mb = fbox.dims.margin_box();
                            floats.push((float_style.float, placed_mb));
                            parent.children.push(fbox);
                            area = float_band(&floats, area.0, 1.);
                            if split_at >= text.len() {
                                continue;
                            }
                            text = text[split_at..].to_owned();
                            raw_text = None;
                            width = ctx.fonts.measure_style(&text, &style);
                        } else {
                            let mut first_style = style.clone();
                            let mut first_bg = inline_bg;
                            let mut fl_tt: Option<TextTransform> = None;
                            for entry in first_letter_chain {
                                apply_typographic_pseudo(
                                    ctx.fonts,
                                    &mut first_style,
                                    &mut first_bg,
                                    &entry.base,
                                    &entry.pseudo,
                                    0,
                                    false,
                                );
                                if (entry.pseudo.own_text_props & tp::TEXT_TRANSFORM) != 0 {
                                    fl_tt = Some(entry.pseudo.text_transform);
                                }
                            }
                            let first_text = if let Some(tt) = fl_tt {
                                first_style.text_transform = tt;
                                apply_text_transform(first_from_orig, tt).into_owned()
                            } else {
                                first_from_text.to_owned()
                            };
                            let first_w = ctx.fonts.measure_style(&first_text, &first_style);
                            let first_asc = Strut::new(ctx.fonts, &first_style).baseline;
                            let first_lh = first_style.line_height;
                            let total_w = if split_at < text.len() {
                                first_w + ctx.fonts.measure_style(&text[split_at..], &style)
                            } else {
                                first_w
                            };
                            if cur_line.is_empty() && total_w > area.2 && !floats.is_empty() {
                                area = float_band(&floats, area.0, total_w);
                            }
                            let first_vert = if style_node == parent_dom
                                || no_inline_box
                                || first_style.display == Display::Contents
                            {
                                Placement::Baseline(first_asc + vertical_shift)
                            } else if matches!(
                                first_style.vertical_align,
                                VerticalAlign::Top
                                    | VerticalAlign::Bottom
                                    | VerticalAlign::TextTop
                                    | VerticalAlign::TextBottom
                                    | VerticalAlign::Middle
                            ) {
                                active_strut.position(&first_style, first_asc, first_lh)
                            } else {
                                Placement::Baseline(first_asc + vertical_shift)
                            };
                            if !no_inline_box {
                                metrics.include(first_vert, first_lh);
                            }
                            let first_x = pen_x;
                            pen_x += first_w;
                            ctx.has_typographic_pseudo_runs = true;
                            cur_line.push(PlacedItem {
                                x_rel: first_x,
                                vertical: first_vert,
                                atom: InlineAtom::Word {
                                    text_node,
                                    style_node,
                                    style: first_style,
                                    text: first_text,
                                    raw_text: None,
                                    width: first_w,
                                    ascent: first_asc,
                                    line_h: first_lh,
                                    leading_space,
                                    break_before,
                                    vertical_shift,
                                    inline_bg: first_bg,
                                    no_inline_box,
                                    first_line_blocked: 0,
                                },
                                space_before: had_space,
                                rtl_level: false,
                                has_typographic_pseudo: true,
                            });
                            if split_at < text.len() {
                                let rest_text = text[split_at..].to_owned();
                                let rest_w = ctx.fonts.measure_style(&rest_text, &style);
                                let rest_vert = if style_node == parent_dom
                                    || no_inline_box
                                    || style.display == Display::Contents
                                {
                                    Placement::Baseline(ascent + vertical_shift)
                                } else if matches!(
                                    style.vertical_align,
                                    VerticalAlign::Top
                                        | VerticalAlign::Bottom
                                        | VerticalAlign::TextTop
                                        | VerticalAlign::TextBottom
                                        | VerticalAlign::Middle
                                ) {
                                    active_strut.position(&style, ascent, line_h)
                                } else {
                                    Placement::Baseline(ascent + vertical_shift)
                                };
                                if !no_inline_box {
                                    metrics.include(rest_vert, line_h);
                                }
                                let rest_x = pen_x;
                                pen_x += rest_w;
                                cur_line.push(PlacedItem {
                                    x_rel: rest_x,
                                    vertical: rest_vert,
                                    atom: InlineAtom::Word {
                                        text_node,
                                        style_node,
                                        style,
                                        text: rest_text,
                                        raw_text: None,
                                        width: rest_w,
                                        ascent,
                                        line_h,
                                        leading_space: 0.0,
                                        break_before: false,
                                        vertical_shift,
                                        inline_bg,
                                        no_inline_box,
                                        first_line_blocked,
                                    },
                                    space_before: false,
                                    rtl_level: false,
                                    has_typographic_pseudo: fl_applied,
                                });
                            }
                            continue;
                        }
                    }
                }

                let allow_emergency_wrap = (matches!(
                    style.overflow_wrap,
                    OverflowWrap::Anywhere | OverflowWrap::BreakWord
                ) || style.word_break == WordBreak::BreakWord)
                    && !no_soft_wrap(style.white_space);
                let mut line_limit = area.2.min(wrap_limit);
                if cur_line.is_empty() && allow_emergency_wrap && width > line_limit + 0.5 {
                    let bounds: Vec<usize> =
                        ferrum_render::text::grapheme_boundaries(&text).collect();
                    if bounds.len() > 2 {
                        let mut start_idx = 0usize;
                        let mut first_chunk = true;
                        while start_idx < bounds.len() - 1 {
                            let mut end_idx = start_idx + 1;
                            let mut chunk_w = ctx
                                .fonts
                                .measure_style(&text[bounds[start_idx]..bounds[end_idx]], &style);
                            while end_idx + 1 < bounds.len() {
                                let cand = ctx.fonts.measure_style(
                                    &text[bounds[start_idx]..bounds[end_idx + 1]],
                                    &style,
                                );
                                if cand > line_limit + 0.5 {
                                    break;
                                }
                                end_idx += 1;
                                chunk_w = cand;
                            }
                            if cur_line.is_empty() && chunk_w > area.2 && !floats.is_empty() {
                                area = float_band(&floats, area.0, chunk_w);
                                line_limit = area.2.min(wrap_limit);
                            }
                            let vertical = if style_node == parent_dom
                                || no_inline_box
                                || style.display == Display::Contents
                            {
                                Placement::Baseline(ascent + vertical_shift)
                            } else if matches!(
                                style.vertical_align,
                                VerticalAlign::Top
                                    | VerticalAlign::Bottom
                                    | VerticalAlign::TextTop
                                    | VerticalAlign::TextBottom
                                    | VerticalAlign::Middle
                            ) {
                                let loop_strut =
                                    if lines.is_empty() { first_line_strut } else { strut };
                                loop_strut.position(&style, ascent, line_h)
                            } else {
                                Placement::Baseline(ascent + vertical_shift)
                            };
                            if !no_inline_box {
                                metrics.include(vertical, line_h);
                            }
                            let x_rel = pen_x;
                            pen_x += chunk_w;
                            cur_line.push(PlacedItem {
                                x_rel,
                                vertical,
                                atom: InlineAtom::Word {
                                    text_node,
                                    style_node,
                                    style: style.clone(),
                                    text: text[bounds[start_idx]..bounds[end_idx]].to_owned(),
                                    raw_text: None,
                                    width: chunk_w,
                                    ascent,
                                    line_h,
                                    leading_space: if first_chunk { leading_space } else { 0.0 },
                                    break_before: first_chunk && break_before,
                                    vertical_shift,
                                    inline_bg,
                                    no_inline_box,
                                    first_line_blocked,
                                },
                                space_before: first_chunk && had_space,
                                rtl_level: false,
                                has_typographic_pseudo: fl_applied,
                            });
                            first_chunk = false;
                            start_idx = end_idx;
                            if start_idx < bounds.len() - 1 {
                                finish_line(
                                    &floats,
                                    &mut lines,
                                    &mut area,
                                    &mut cur_line,
                                    &mut pen_x,
                                    &mut pending_space,
                                    &mut pending_space_wrappable,
                                    &mut metrics,
                                    false,
                                );
                                line_limit = area.2.min(wrap_limit);
                            }
                        }
                        continue;
                    }
                }

                if cur_line.is_empty() && width > area.2 && !floats.is_empty() {
                    area = float_band(&floats, area.0, width);
                }
                let vertical = if style_node == parent_dom
                    || no_inline_box
                    || style.display == Display::Contents
                {
                    Placement::Baseline(ascent + vertical_shift)
                } else if matches!(
                    style.vertical_align,
                    VerticalAlign::Top
                        | VerticalAlign::Bottom
                        | VerticalAlign::TextTop
                        | VerticalAlign::TextBottom
                        | VerticalAlign::Middle
                ) {
                    active_strut.position(&style, ascent, line_h)
                } else {
                    Placement::Baseline(ascent + vertical_shift)
                };
                if !no_inline_box {
                    metrics.include(vertical, line_h);
                }
                let x_rel = pen_x;
                pen_x += width;
                cur_line.push(PlacedItem {
                    x_rel,
                    vertical,
                    atom: InlineAtom::Word {
                        text_node,
                        style_node,
                        style,
                        text,
                        raw_text,
                        width,
                        ascent,
                        line_h,
                        leading_space,
                        break_before,
                        vertical_shift,
                        inline_bg,
                        no_inline_box,
                        first_line_blocked,
                    },
                    space_before: had_space,
                    rtl_level: false,
                    has_typographic_pseudo: fl_applied,
                });
            }
            InlineAtom::AtomicBox { node: b, outer_ws } => {
                if lines.is_empty() {
                    applied_first_letter = true;
                }
                let had_space = had_break || pending_space > 0.0;
                had_break = false;
                let mb = b.dims.margin_box();
                let sp = if cur_line.is_empty() { 0.0 } else { pending_space };
                let prev_is_nowrap = cur_line.last().is_some_and(|p| match &p.atom {
                    InlineAtom::Word { style: ps, .. } => no_soft_wrap(ps.white_space),
                    InlineAtom::AtomicBox { outer_ws: pws, .. } => no_soft_wrap(*pws),
                    _ => false,
                });
                let no_break_before =
                    !pending_space_wrappable && no_soft_wrap(outer_ws) && prev_is_nowrap;
                if !no_break_before && !cur_line.is_empty() && pen_x + sp + mb.width > area.2.min(wrap_limit) + 0.5 {
                    finish_line(
                        &floats,
                        &mut lines,
                        &mut area,
                        &mut cur_line,
                        &mut pen_x,
                        &mut pending_space,
                        &mut pending_space_wrappable,
                        &mut metrics,
                        false,
                    );
                } else {
                    pen_x += sp;
                }
                pending_space = 0.0;
                pending_space_wrappable = false;
                if cur_line.is_empty() && mb.width > area.2 && !floats.is_empty() {
                    area = float_band(&floats, area.0, mb.width);
                }
                let vertical = strut.position(&b.style, line_box::atomic_baseline(&b), mb.height);
                metrics.include(vertical, mb.height);
                let x_rel = pen_x;
                pen_x += mb.width;
                cur_line.push(PlacedItem {
                    x_rel,
                    vertical,
                    atom: InlineAtom::AtomicBox { node: b, outer_ws },
                    space_before: had_space,
                    rtl_level: false,
                    has_typographic_pseudo: false,
                });
            }
        }
    }

    if !cur_line.is_empty() {
        let (ascent, height) = metrics.finish();
        lines.push(Line {
            items: cur_line,
            width: pen_x,
            ascent,
            height,
            area,
            bidi_reordered: false,
            hard_break_after: false,
        });
    }

    let limit = parent.style.line_clamp.unwrap_or(usize::MAX);
    let clamped = lines.len() > limit;
    lines.truncate(limit);
    for (index, line) in lines.iter_mut().enumerate() {
        if !(clamped && index + 1 == limit
            || parent.style.text_overflow_ellipsis && parent.style.overflow_hidden
                && line.width > line.area.2 + 0.5)
        {
            continue;
        }
        // Preserve the styles and identity of the remaining runs. Only
        // shorten the last visible word, at a Unicode scalar boundary.
        while let Some(item) = line.items.last_mut() {
            let only = item.x_rel == 0.;
            if let InlineAtom::Word { text, width, style, .. } = &mut item.atom {
                let mut measure = |s: &str| ctx.fonts.measure_style(s, &style);
                let dots = measure("\u{2026}");
                let room = line.area.2 - item.x_rel - dots;
                if room >= 0. || only {
                    if *width > room {
                        let stops: Vec<usize> =
                            ferrum_render::text::grapheme_boundaries(text).collect();
                        let mut lo = 0usize;
                        let mut hi = stops.len().saturating_sub(1);
                        while lo < hi {
                            let mid = lo + (hi - lo).div_ceil(2);
                            if measure(&text[..stops[mid]]) <= room {
                                lo = mid;
                            } else {
                                hi = mid - 1;
                            }
                        }
                        text.truncate(stops[lo]);
                    }
                    text.push('\u{2026}');
                    *width = measure(text);
                    line.width = item.x_rel + *width;
                    break;
                }
            }
            line.items.pop();
        }
    }

    let fragmented = columns.filter(|_| !lines.is_empty()).map(|columns| {
        let heights: Vec<_> = lines.iter().map(|line| line.height).collect();
        let (locations, height) = columns.distribute(&heights);
        for (line, fragment) in lines.iter_mut().zip(&locations) {
            line.area = (start_y + fragment.y, start_x + fragment.x, columns.width);
        }
        (locations, height)
    });
    let align_offset = |avail_w: f32, line_w: f32| match align {
            TextAlign::Center => ((avail_w - line_w) * 0.5).max(0.0),
            TextAlign::Right => (avail_w - line_w).max(0.0),
            _ => 0.0,
    };

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum LineDir {
        L,
        R,
        Num,
        Neutral,
    }
    let classify_text = |s: &str| -> LineDir {
        let mut saw_digit = false;
        for ch in s.chars() {
            let cp = ch as u32;
            if ch.is_ascii_digit() || matches!(cp, 0x0660..=0x0669 | 0x06F0..=0x06F9) {
                saw_digit = true;
                continue;
            }
            if matches!(
                cp,
                0x060C | 0x061B | 0x061F | 0x066A | 0x066B | 0x066C | 0xFD3E | 0xFD3F
            ) {
                continue;
            }
            if ferrum_render::text::is_rtl_char(ch) {
                return LineDir::R;
            }
            if ch.is_alphabetic() {
                return LineDir::L;
            }
        }
        if saw_digit { LineDir::Num } else { LineDir::Neutral }
    };
    let classify_atom = |atom: &InlineAtom| -> LineDir {
        match atom {
            InlineAtom::Word { text, .. } => classify_text(text),
            InlineAtom::AtomicBox { node: abox, .. } => {
                if !abox.style.direction_rtl {
                    // Explicit `dir="ltr"` atomic inline (e.g. `<span dir="ltr">`).
                    if parent.style.direction_rtl {
                        return LineDir::L;
                    }
                }
                for run in &abox.text_runs {
                    let d = classify_text(&run.text);
                    if d != LineDir::Neutral {
                        return d;
                    }
                }
                for child in &abox.children {
                    for run in &child.text_runs {
                        let d = classify_text(&run.text);
                        if d != LineDir::Neutral {
                            return d;
                        }
                    }
                }
                LineDir::Neutral
            }
            _ => LineDir::Neutral,
        }
    };
    let atom_width = |atom: &InlineAtom| -> f32 {
        match atom {
            InlineAtom::Word { width, .. } => *width,
            InlineAtom::AtomicBox { node: abox, .. } => abox.dims.margin_box().width,
            _ => 0.0,
        }
    };

    // Resolve UAX #9 embedding levels across each bidi paragraph (spanning
    // soft-wrapped lines, separated only by explicit `<br>` hard breaks), then
    // apply UAX #9 L2 visual reordering per line BEFORE resolving inline anchors
    // (`ctx.inline_containers`, `ctx.static_positions`) so positioned descendants
    // align with the visual placement of their owners.
    let para_rtl = parent.style.direction_rtl;
    let para_level: u8 = if para_rtl { 1 } else { 0 };
    let mut p_start = 0usize;
    while p_start < lines.len() {
        let mut p_end = p_start + 1;
        while p_end < lines.len() && !lines[p_end - 1].hard_break_after {
            p_end += 1;
        }
        let para_has_rtl = lines[p_start..p_end].iter().any(|line| {
            line.items.iter().any(|p| match &p.atom {
                InlineAtom::Word { text, style, .. } => {
                    (style.unicode_bidi.is_override() && style.direction_rtl)
                        || text.chars().any(|ch| {
                            ferrum_render::text::is_rtl_char(ch)
                                || matches!(ch, '\u{0660}'..='\u{0669}')
                        })
                }
                InlineAtom::AtomicBox { .. } => classify_atom(&p.atom) == LineDir::R,
                _ => false,
            })
        });
        if !para_rtl && !para_has_rtl {
            p_start = p_end;
            continue;
        }

        // Build one logical character stream for the entire bidi paragraph so
        // W1-W7 / N1-N2 / I1-I2 preserve directional context across soft wraps.
        struct ItemSpan {
            gap_before: Option<(f32, usize)>,
            char_start: usize,
            char_end: usize,
        }
        let mut para_text = String::new();
        let mut char_pos = 0usize;
        let mut line_spans: Vec<Vec<ItemSpan>> = Vec::with_capacity(p_end - p_start);
        for li in p_start..p_end {
            let line = &lines[li];
            if li > p_start && line.items.first().is_some_and(|it| it.space_before) {
                para_text.push(' ');
                char_pos += 1;
            }
            let mut spans = Vec::with_capacity(line.items.len());
            let mut prev_end = 0.0f32;
            for (idx, placed) in line.items.iter().enumerate() {
                let gap = (placed.x_rel - prev_end).max(0.0);
                let gap_before = if idx > 0 && gap > 0.01 {
                    let g_idx = char_pos;
                    para_text.push(' ');
                    char_pos += 1;
                    Some((gap, g_idx))
                } else {
                    None
                };
                let char_start = char_pos;
                match &placed.atom {
                    InlineAtom::Word { text, style, .. } => {
                        if style.unicode_bidi.is_override() {
                            let rep = if style.direction_rtl { '\u{05D0}' } else { 'A' };
                            let n = text.chars().count().max(1);
                            for _ in 0..n {
                                para_text.push(rep);
                            }
                            char_pos += n;
                        } else {
                            para_text.push_str(text);
                            char_pos += text.chars().count();
                        }
                    }
                    _ => {
                        let rep = if parent.style.unicode_bidi.is_override() {
                            if parent.style.direction_rtl { '\u{05D0}' } else { 'A' }
                        } else {
                            match classify_atom(&placed.atom) {
                                LineDir::L => 'A',
                                LineDir::R => '\u{05D0}',
                                LineDir::Num => '0',
                                LineDir::Neutral => '\u{FFFC}',
                            }
                        };
                        para_text.push(rep);
                        char_pos += 1;
                    }
                }
                spans.push(ItemSpan {
                    gap_before,
                    char_start,
                    char_end: char_pos,
                });
                prev_end = placed.x_rel + atom_width(&placed.atom);
            }
            line_spans.push(spans);
        }

        let para_levels = ferrum_render::text::resolve_bidi_levels(&para_text, Some(para_rtl));

        #[derive(Clone, Copy)]
        enum Slot {
            Item(usize),
            Gap(f32),
        }
        for (offset, spans) in line_spans.into_iter().enumerate() {
            let li = p_start + offset;
            let line = &mut lines[li];
            if line.items.is_empty() {
                continue;
            }
            let needs_split = line.items.iter().zip(spans.iter()).any(|(p, sp)| {
                matches!(&p.atom, InlineAtom::Word { .. })
                    && sp.char_end.saturating_sub(sp.char_start) > 1
                    && para_levels[sp.char_start..sp.char_end]
                        .windows(2)
                        .any(|w| w[0] != w[1])
            });

            let mut resolved_items: Vec<(Option<(f32, usize)>, u8)> =
                Vec::with_capacity(line.items.len() + 2);
            if needs_split {
                let mut cursor_x = 0.0f32;
                let mut prev_old_end = 0.0f32;
                let mut new_items = Vec::with_capacity(line.items.len() + 2);
                let mut boundary_map = Vec::with_capacity(line.items.len() + 1);
                for (placed, sp) in std::mem::take(&mut line.items).into_iter().zip(spans) {
                    boundary_map.push(new_items.len());
                    let gap = (placed.x_rel - prev_old_end).max(0.0);
                    cursor_x += gap;
                    let old_w = atom_width(&placed.atom);
                    prev_old_end = placed.x_rel + old_w;
                    let item_lvls = &para_levels[sp.char_start..sp.char_end];
                    let has_mixed_lvls =
                        item_lvls.len() > 1 && item_lvls.windows(2).any(|w| w[0] != w[1]);
                    if has_mixed_lvls
                        && let InlineAtom::Word {
                            text_node,
                            style_node,
                            style,
                            text,
                            ascent,
                            line_h,
                            leading_space,
                            break_before,
                            vertical_shift,
                            inline_bg,
                            no_inline_box,
                            ..
                        } = placed.atom
                    {
                        let mut parts: Vec<(&str, u8)> = Vec::new();
                        let mut start_b = 0usize;
                        let mut prev_lvl = item_lvls[0];
                        for ((byte_idx, _), &lvl) in
                            text.char_indices().zip(item_lvls.iter()).skip(1)
                        {
                            if lvl != prev_lvl {
                                parts.push((&text[start_b..byte_idx], prev_lvl));
                                start_b = byte_idx;
                                prev_lvl = lvl;
                            }
                        }
                        if start_b < text.len() {
                            parts.push((&text[start_b..], prev_lvl));
                        }
                        for (pi, (part, lvl)) in parts.into_iter().enumerate() {
                            let pw = ctx.fonts.measure_style(part, &style);
                            new_items.push(PlacedItem {
                                x_rel: cursor_x,
                                vertical: placed.vertical,
                                atom: InlineAtom::Word {
                                    text_node,
                                    style_node,
                                    style: style.clone(),
                                    text: part.to_owned(),
                                    raw_text: None,
                                    width: pw,
                                    ascent,
                                    line_h,
                                    leading_space: if pi == 0 { leading_space } else { 0.0 },
                                    break_before: pi == 0 && break_before,
                                    vertical_shift,
                                    inline_bg,
                                    no_inline_box,
                                    first_line_blocked: 0,
                                },
                                space_before: if pi == 0 { placed.space_before } else { false },
                                rtl_level: false,
                                has_typographic_pseudo: placed.has_typographic_pseudo,
                            });
                            resolved_items.push((if pi == 0 { sp.gap_before } else { None }, lvl));
                            cursor_x += pw;
                        }
                    } else {
                        let lvl = item_lvls.first().copied().unwrap_or(para_level);
                        new_items.push(PlacedItem { x_rel: cursor_x, ..placed });
                        resolved_items.push((sp.gap_before, lvl));
                        cursor_x += old_w;
                    }
                }
                boundary_map.push(new_items.len());
                line.items = new_items;
                line.width = cursor_x;
                for (_, a_line, a_item, _, _, _) in &mut anchors {
                    if *a_line == li {
                        let idx = (*a_item).min(boundary_map.len() - 1);
                        *a_item = boundary_map[idx];
                    }
                }
            } else {
                for sp in spans {
                    let lvl = para_levels
                        .get(sp.char_start)
                        .copied()
                        .unwrap_or(para_level);
                    resolved_items.push((sp.gap_before, lvl));
                }
            }

            let mut slots = Vec::with_capacity(resolved_items.len() * 2);
            let mut slot_levels = Vec::with_capacity(resolved_items.len() * 2);
            for (idx, (gap_before, lvl)) in resolved_items.into_iter().enumerate() {
                if let Some((g_w, g_char_idx)) = gap_before {
                    slots.push(Slot::Gap(g_w));
                    slot_levels.push(para_levels[g_char_idx]);
                }
                slots.push(Slot::Item(idx));
                slot_levels.push(lvl);
            }

            let n = slots.len();
            let max_level = slot_levels.iter().copied().max().unwrap_or(0);
            if max_level > 0 {
                let min_odd = slot_levels
                    .iter()
                    .copied()
                    .filter(|&l| l % 2 == 1)
                    .min()
                    .unwrap_or(1);
                let mut lvl = max_level;
                while lvl >= min_odd {
                    let mut j = 0;
                    while j < n {
                        if slot_levels[j] >= lvl {
                            let s = j;
                            while j < n && slot_levels[j] >= lvl {
                                j += 1;
                            }
                            slots[s..j].reverse();
                            slot_levels[s..j].reverse();
                        } else {
                            j += 1;
                        }
                    }
                    if lvl == 0 {
                        break;
                    }
                    lvl -= 1;
                }
                // Assign visual X offsets while keeping `line.items` (and thus
                // `parent.text_runs` / `parent.children`) in logical DOM order for
                // find-in-page, selection extraction, and CSS painting order.
                let mut cursor = 0.0f32;
                for (slot, level) in slots.into_iter().zip(slot_levels.into_iter()) {
                    match slot {
                        Slot::Gap(g) => cursor += g,
                        Slot::Item(idx) => {
                            line.items[idx].x_rel = cursor;
                            line.items[idx].rtl_level = level % 2 == 1;
                            cursor += atom_width(&line.items[idx].atom);
                        }
                    }
                }
                line.bidi_reordered = true;
            }
        }
        p_start = p_end;
    }

    let visual_anchor_x = |line: &Line, item_idx: usize, logical_pen: f32, lead_gap: f32| -> f32 {
        if !line.bidi_reordered {
            return logical_pen;
        }
        let clamped = item_idx.min(line.items.len());
        if clamped > 0 {
            let prev = &line.items[clamped - 1];
            if prev.rtl_level {
                (prev.x_rel - lead_gap).max(0.0)
            } else {
                (prev.x_rel + atom_width(&prev.atom) + lead_gap).min(line.width)
            }
        } else if let Some(first) = line.items.first() {
            if first.rtl_level {
                first.x_rel + atom_width(&first.atom)
            } else {
                first.x_rel
            }
        } else if para_rtl {
            line.width
        } else {
            0.0
        }
    };
    let visual_span_bounds = |line: &Line, from: usize, to: usize| -> Option<(f32, f32)> {
        let lo = from.min(line.items.len());
        let hi = to.min(line.items.len());
        if lo >= hi {
            return None;
        }
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        for item in &line.items[lo..hi] {
            let left = item.x_rel;
            let right = left + atom_width(&item.atom);
            min_x = min_x.min(left);
            max_x = max_x.max(right);
        }
        Some((min_x, max_x))
    };

    let mut starts: HashMap<NodeId, (usize, usize)> = HashMap::new();
    let mut box_starts: HashMap<NodeId, (usize, usize, Rect)> = HashMap::new();
    // Vertical extent of an inline element's border box: the font box of its
    // own style, raised/lowered by its inline ancestors' vertical-align.
    let container = parent.dims.content;
    let inline_vertical = |ctx: &mut LayoutSession<'_, '_>,
                           id: NodeId,
                           line_idx: usize,
                           line_top: f32|
     -> Option<(f32, f32, f32, f32)> {
        let (fam, size, weight, italic) = {
            let st = ctx.styles.get(&id)?;
            (st.font_family.clone(), st.font_size, st.font_weight, st.italic)
        };
        let mut shift = 0.0f32;
        let mut rel_dx = 0.0f32;
        let mut rel_dy = 0.0f32;
        let mut cur = Some(id);
        let mut steps = 0usize;
        while let Some(n) = cur {
            if n == parent_dom || steps > 64 {
                break;
            }
            if let Some(st) = ctx.styles.get(&n)
                && matches!(st.display, Display::Inline | Display::Contents)
            {
                let parent_fs = ctx
                    .doc
                    .nodes
                    .get(n.0)
                    .and_then(|x| x.parent)
                    .and_then(|p| ctx.styles.get(&p))
                    .map_or(size, |ps| ps.font_size);
                match &st.vertical_align {
                    VerticalAlign::Super => shift += parent_fs / 3.0 + 1.0,
                    VerticalAlign::Sub => shift -= parent_fs / 5.0 + 1.0,
                    VerticalAlign::Offset(v) => shift += v.resolve_or(st.line_height, 0.0),
                    _ => {}
                }
                if st.display == Display::Inline && st.position == Position::Relative {
                    let (dx, dy) = relative_delta(st, container);
                    rel_dx += dx;
                    rel_dy += dy;
                }
            }
            cur = ctx.doc.nodes.get(n.0).and_then(|x| x.parent);
            steps += 1;
        }
        let (asc, desc) = ctx
            .fonts
            .font_vertical_metrics(&fam, size, weight, italic);
        let line_ascent = lines.get(line_idx).map_or(0.0, |l| l.ascent);
        Some((
            rel_dx,
            rel_dy,
            line_top + line_ascent - shift - asc + rel_dy,
            (asc - desc).max(0.0),
        ))
    };
    for (anchor, index, item_idx, pen, lead_gap, follows_content) in anchors {
        let (y, x, width) = lines.get(index).map_or(area, |line| line.area);
        let line_width = lines.get(index).map_or(0., |line| line.width);
        let height = lines.get(index).map_or(parent.style.line_height, |line| line.height);
        let line_left = x + align_offset(width, line_width) - parent.dims.content.x;
        let vis_pen = lines
            .get(index)
            .map_or(pen, |line| visual_anchor_x(line, item_idx, pen, lead_gap));
        let x = line_left + vis_pen;
        let y = y - parent.dims.content.y;
        match anchor {
            InlineAnchor::Empty(id) => {
                let mut item = LayoutNode::new(Some(id), ctx.styles[&id].clone());
                item.dims.content = Rect {
                    x: x + parent.dims.content.x,
                    y: y + parent.dims.content.y,
                    width: 0.,
                    height: lines.get(index).map_or(0., |line| line.height),
                };
                parent.children.push(item);
            }
            InlineAnchor::Positioned(id) => {
                let pos = if needs_inline_position(&ctx.styles[&id]) {
                    StaticPosition { x, y }
                } else {
                    // A hypothetical block starts below preceding inline
                    // content, but does not itself force a break in the line.
                    StaticPosition { x: 0., y: if follows_content { y + height } else { y } }
                };
                ctx.static_positions.insert(id, pos);
            }
            InlineAnchor::BoundsStart(id) => {
                let mut rect = if let Some(line) = lines.get(index)
                    && line.bidi_reordered
                {
                    if let Some((min_x, max_x)) =
                        visual_span_bounds(line, item_idx, line.items.len())
                    {
                        Rect {
                            x: line_left + min_x,
                            y,
                            width: (max_x - min_x).max(0.),
                            height,
                        }
                    } else {
                        Rect { x, y, width: 0., height }
                    }
                } else {
                    Rect { x, y, width: (line_width - pen).max(0.), height }
                };
                if let Some((_, _, top, h)) = inline_vertical(ctx, id, index, y) {
                    rect.y = top;
                    rect.height = h;
                }
                box_starts.insert(id, (index, item_idx, rect));
            }
            InlineAnchor::BoundsEnd(id) => {
                if let Some((start_line, start_item, mut rect)) = box_starts.remove(&id) {
                    let vertical = inline_vertical(ctx, id, index, y);
                    if start_line == index {
                        if let Some(line) = lines.get(index) {
                            if line.bidi_reordered {
                                if let Some((min_x, max_x)) =
                                    visual_span_bounds(line, start_item, item_idx)
                                {
                                    rect.x = line_left + min_x;
                                    rect.width = (max_x - min_x).max(0.);
                                } else {
                                    rect.width = 0.;
                                }
                            } else {
                                rect.width = (line_left + pen.min(line_width) - rect.x).max(0.);
                            }
                        }
                        if let Some((dx, _, top, h)) = vertical {
                            rect.x += dx;
                            rect.y = top;
                            rect.height = h;
                        }
                    } else {
                        // If the inline's first item wrapped to the next line,
                        // the start anchor sat after the previous line's last
                        // item and the inline has no box on the start line.
                        let start_items = lines.get(start_line).map_or(0, |l| l.items.len());
                        let (dx, _, end_top, end_h) = vertical.unwrap_or((0., 0., y, height));
                        if start_item >= start_items {
                            rect.x = line_left + dx;
                            rect.width = pen.min(line_width).max(0.);
                            rect.y = end_top;
                            rect.height = end_h;
                        } else {
                            // Multi-line inline: union of the first and last
                            // fragments spans the whole inline box.
                            let line_right = line_left + pen.min(line_width);
                            let left = rect.x.min(line_left);
                            let right = rect.right().max(line_right);
                            rect.x = left + dx;
                            rect.width = (right - left).max(0.);
                            let top = rect.y.min(end_top);
                            let bottom = rect.bottom().max(end_top + end_h);
                            rect.y = top;
                            rect.height = (bottom - top).max(0.);
                        }
                    }
                    parent.inline_boxes.push((id, rect));
                }
            }
            InlineAnchor::Start(id) => {
                starts.insert(id, (index, item_idx));
                let rect = if let Some(line) = lines.get(index)
                    && line.bidi_reordered
                {
                    if let Some((min_x, max_x)) =
                        visual_span_bounds(line, item_idx, line.items.len())
                    {
                        Rect {
                            x: line_left + min_x,
                            y,
                            width: (max_x - min_x).max(0.),
                            height,
                        }
                    } else {
                        Rect { x, y, width: 0., height }
                    }
                } else {
                    // Hold the start fragment's remaining width until the end
                    // marker tells us whether this inline crosses a line break.
                    Rect { x, y, width: (line_width - pen).max(0.), height }
                };
                ctx.inline_containers.insert(id, rect);
            }
            InlineAnchor::End(id) => {
                let rtl = ctx.styles[&id].direction_rtl;
                let start_info = starts.remove(&id);
                if let Some((places, _)) = &fragmented
                    && let Some((first, _)) = start_info
                    && first < places.len()
                {
                    let trailing_break = !follows_content && index > first;
                    let last = (index - usize::from(trailing_break)).min(places.len() - 1);
                    if places[first].column != places[last].column
                        && places[last].column - places[first].column < 1000
                        && ctx.fragment_count < 32768
                    {
                        let start = ctx.inline_containers[&id];
                        let end = &lines[last];
                        let end_left = start_x - parent.dims.content.x + align_offset(end.area.2, end.width);
                        let (left, right) = if rtl {
                            let end_min = if !trailing_break && end.bidi_reordered {
                                visual_span_bounds(end, 0, item_idx).map_or(0., |(min_x, _)| min_x)
                            } else {
                                0.
                            };
                            (end_left + end_min, start.right() - places[first].x)
                        } else {
                            let end_pen = if trailing_break {
                                end.width
                            } else if end.bidi_reordered {
                                visual_span_bounds(end, 0, item_idx)
                                    .map_or(vis_pen.min(end.width), |(_, max_x)| max_x)
                            } else {
                                pen.min(end.width)
                            };
                            (start.x - places[first].x, end_left + end_pen)
                        };
                        let mut pieces = Vec::new();
                        let mut i = first;
                        while i <= last {
                            let begin = i;
                            while i < last && places[i + 1].column == places[begin].column {
                                i += 1;
                            }
                            pieces.push(Rect {
                                x: left + places[begin].x,
                                y: lines[begin].area.0 - parent.dims.content.y,
                                width: (right - left).max(0.),
                                height: lines[i].area.0 + lines[i].height - lines[begin].area.0,
                            });
                            i += 1;
                        }
                        ctx.inline_containers.insert(id, pieces[0]);
                        ctx.fragment_count += pieces.len();
                        ctx.inline_pieces.insert(id, pieces);
                        continue;
                    }
                }
                if let Some(rect) = ctx.inline_containers.get_mut(&id) {
                    if let Some((start_line, start_item)) = start_info
                        && start_line == index
                        && let Some(line) = lines.get(index)
                        && line.bidi_reordered
                    {
                        if let Some((min_x, max_x)) =
                            visual_span_bounds(line, start_item, item_idx)
                        {
                            rect.x = line_left + min_x;
                            rect.width = (max_x - min_x).max(0.);
                        } else {
                            rect.x = x;
                            rect.width = 0.;
                        }
                    } else if rtl && y > rect.y {
                        // A pending space at the end of the line collapses away.
                        // For a fragmented RTL inline the logical start is the
                        // right edge of its first fragment and the logical end
                        // is the left edge of the last one.
                        let end_x = if let Some(line) = lines.get(index)
                            && line.bidi_reordered
                            && let Some((min_x, _)) = visual_span_bounds(line, 0, item_idx)
                        {
                            line_left + min_x
                        } else {
                            line_left
                        };
                        rect.width = (rect.right() - end_x).max(0.);
                        rect.x = end_x;
                    } else if let Some(line) = lines.get(index)
                        && line.bidi_reordered
                        && let Some((_, max_x)) = visual_span_bounds(line, 0, item_idx)
                    {
                        rect.width = (line_left + max_x - rect.x).max(0.);
                    } else {
                        rect.width = (line_left + pen.min(line_width) - rect.x).max(0.);
                    }
                    rect.height = (y + height - rect.y).max(0.);
                }
            }
        }
    }

    let mut line_y = start_y;
    let had_lines = !lines.is_empty();
    for Line { items: items_in_line, width: line_w, ascent: line_asc, height: line_h, area: (y, start_x, avail_w), bidi_reordered, .. } in lines {
        line_y = y;
        let align_offset = align_offset(avail_w, line_w);
        parent.last_baseline = Some(line_y + line_asc - parent.dims.content.y);

        for placed in items_in_line {
            let abs_x = start_x + align_offset + placed.x_rel;
            match placed.atom {
                InlineAtom::Word {
                    text_node,
                    style_node,
                    mut style,
                    text,
                    width,
                    ascent,
                    line_h: w_lh,
                    inline_bg,
                    ..
                } => {
                    if bidi_reordered {
                        style.direction_rtl = placed.rtl_level;
                    }
                    // Generated inline text belongs to its owner's element,
                    // but its relative inset belongs to the pseudo-element.
                    let (dx, dy) = if text_node == style_node {
                        relative_delta(&style, parent.dims.content)
                    } else {
                        (0., 0.)
                    };
                    let top = line_y + placed.vertical.top(line_asc, line_h, w_lh) + dy;
                    let (paint_text, logical_text) =
                        if style.unicode_bidi.is_override() && style.direction_rtl {
                            let vis = reverse_rtl_override_clusters(&text);
                            let log = (vis != text).then_some(text);
                            (vis, log)
                        } else {
                            (text, None)
                        };
                    parent.text_runs.push(TextRun {
                        text_node,
                        style_node,
                        style,
                        rect: Rect {
                            x: abs_x + dx,
                            y: top,
                            width,
                            height: w_lh.min(line_h),
                        },
                        baseline_y: top + ascent,
                        text: paint_text,
                        logical_text,
                        inline_bg,
                        space_before: placed.space_before,
                        has_typographic_pseudo: placed.has_typographic_pseudo,
                        vertical: false,
                        vertical_rotated: false,
                        vertical_ccw: false,
                    });
                }
                InlineAtom::AtomicBox { node: mut abox, .. } => {
                    let mb = abox.dims.margin_box();
                    let target_y = line_y + placed.vertical.top(line_asc, line_h, mb.height);
                    abox.translate_subtree(abs_x - mb.x, target_y - mb.y);
                    parent.children.push(abox);
                }
                InlineAtom::LineBreak | InlineAtom::Anchor(_) => {}
            }
        }
        line_y += line_h;
    }

    if had_lines || applied_first_letter {
        ctx.consumed_first_line = true;
    }

    fragmented.map_or(line_y - start_y, |(_, height)| height)
}

// ============================================================================
// Flexbox Formatting Context
// ============================================================================

fn table_first_row(table: &LayoutNode) -> Option<&LayoutNode> {
    for child in &table.children {
        if is_out_of_flow(&child.style) || child.style.display == Display::TableCaption {
            continue;
        }
        if matches!(
            child.style.display,
            Display::TableRowGroup | Display::TableHeaderGroup | Display::TableFooterGroup
        ) {
            if let Some(row) = child.children.iter().find(|n| !is_out_of_flow(&n.style)) {
                return Some(row);
            }
            continue;
        }
        return Some(child);
    }
    None
}

fn first_inflow_baseline_y(node: &LayoutNode) -> Option<f32> {
    if matches!(node.style.display, Display::Table | Display::InlineTable) {
        return table_first_baseline_y(node);
    }
    if let Some(run) = node.text_runs.first() {
        return Some(run.baseline_y);
    }
    for child in &node.children {
        if is_out_of_flow(&child.style) {
            continue;
        }
        if let Some(y) = first_inflow_baseline_y(child) {
            return Some(y);
        }
    }
    None
}

pub(super) fn table_first_baseline_y(table: &LayoutNode) -> Option<f32> {
    let row = table_first_row(table)?;
    // CSS 2.2 §17.5.3 / CSS Align 3 §9.1: a table's first baseline comes from
    // its first row's baseline-aligned cells (ignoring captions); if no cell
    // exports an in-flow text baseline, fall back to the row's content bottom.
    let mut best_baseline: Option<f32> = None;
    for cell in &row.children {
        if is_out_of_flow(&cell.style) || cell.style.cell_align != ferrum_css::style::CellAlign::Baseline {
            continue;
        }
        if let Some(y) = first_inflow_baseline_y(cell) {
            best_baseline = Some(best_baseline.map_or(y, |cur| cur.max(y)));
        }
    }
    if best_baseline.is_some() {
        return best_baseline;
    }
    for cell in &row.children {
        if is_out_of_flow(&cell.style) {
            continue;
        }
        if let Some(y) = first_inflow_baseline_y(cell) {
            return Some(y);
        }
    }
    row.children
        .iter()
        .filter(|c| !is_out_of_flow(&c.style))
        .map(|c| c.dims.content.bottom())
        .reduce(f32::max)
        .or_else(|| Some(row.dims.content.bottom()))
}

fn first_baseline_offset(item: &LayoutNode) -> f32 {
    let top = item.dims.margin_box().y;
    if matches!(item.style.display, Display::Table | Display::InlineTable) {
        return table_first_baseline_y(item)
            .map_or(item.dims.margin_box().height, |y| y - top);
    }
    let mut child = item;
    loop {
        if matches!(child.style.display, Display::Table | Display::InlineTable) {
            return table_first_baseline_y(child)
                .map_or(child.dims.border_box().bottom() - top, |y| y - top);
        }
        if let Some(run) = child.text_runs.first() {
            return run.baseline_y - top;
        }
        let Some(next) = child.children.iter().find(|n| !is_out_of_flow(&n.style)) else {
            return child.dims.border_box().bottom() - top;
        };
        child = next;
    }
}

enum FlexChild {
    Node(NodeId),
    TextRun(Vec<FlowItem>),
    Pseudo { owner: Option<NodeId>, before: bool },
}

impl FlexChild {
    fn pseudo_owner(&self) -> Option<NodeId> {
        match *self {
            Self::Pseudo { owner, .. } => owner,
            _ => None,
        }
    }

    fn generated<'a>(
        &self,
        styles: &'a HashMap<NodeId, ComputedStyle>,
        parent: &'a ComputedStyle,
    ) -> Option<(&'a ComputedStyle, &'a str)> {
        let Self::Pseudo { owner, before } = *self else {
            return None;
        };
        let host = match owner {
            Some(id) => styles.get(&id)?,
            None => parent,
        };
        let (style, text) = if before {
            (host.before_block.as_deref()?, host.before_content.as_deref()?)
        } else {
            (host.after_block.as_deref()?, host.after_content.as_deref()?)
        };
        (style.display != Display::None && !is_out_of_flow(style)).then_some((style, text))
    }
}

fn collect_box_flow_children(
    ctx: &LayoutSession<'_, '_>,
    dom_id: NodeId,
    host_style: &ComputedStyle,
) -> Vec<FlexChild> {
    let mut raw_kids = Vec::new();
    collect_flow_items_ex(ctx.doc, ctx.styles, dom_id, 0, true, &mut raw_kids);
    let mut item_ids: Vec<FlexChild> = Vec::with_capacity(raw_kids.len() + 2);
    let mut text_run: Vec<FlowItem> = Vec::new();
    let flush_text_run =
        |doc: &Document,
         styles: &HashMap<NodeId, ComputedStyle>,
         host_style: &ComputedStyle,
         run: &mut Vec<FlowItem>,
         out: &mut Vec<FlexChild>| {
            if run.is_empty() {
                return;
            }
            let items = std::mem::take(run);
            let has_content = items.iter().any(|it| match *it {
                FlowItem::Pseudo { owner, before } => {
                    let host = if owner == dom_id {
                        Some(host_style)
                    } else {
                        styles.get(&owner)
                    };
                    host.and_then(|st| generated::part(st, before))
                        .is_some_and(|(pseudo, text)| {
                            pseudo.mask_image_url.is_some()
                                || pseudo.content_url.is_some()
                                || !text.chars().all(is_css_collapsible_ws)
                        })
                }
                FlowItem::Node(id) => matches!(
                    &doc.nodes[id.0].kind,
                    NodeKind::Text(t) if !t.chars().all(is_css_collapsible_ws)
                ),
            });
            if has_content {
                out.push(FlexChild::TextRun(items));
            }
        };

    if let Some(p) = host_style.before_block.as_deref()
        && p.display != Display::None
        && !is_out_of_flow(p)
        && host_style.before_content.is_some()
    {
        if p.display == Display::Contents {
            text_run.push(FlowItem::Pseudo {
                owner: dom_id,
                before: true,
            });
        } else {
            item_ids.push(FlexChild::Pseudo {
                owner: None,
                before: true,
            });
        }
    }
    for flow in raw_kids {
        match flow {
            FlowItem::Pseudo { owner, before } => {
                let Some(ost) = ctx.styles.get(&owner) else {
                    continue;
                };
                let pst = if before {
                    ost.before_block.as_deref()
                } else {
                    ost.after_block.as_deref()
                };
                if let Some(p) = pst {
                    if p.display == Display::Contents {
                        text_run.push(flow);
                    } else if p.display != Display::None {
                        // CSS Grid §6.1 / Flexbox §4: an out-of-flow box still splits the
                        // surrounding text into separate anonymous items.
                        flush_text_run(ctx.doc, ctx.styles, host_style, &mut text_run, &mut item_ids);
                        if !is_out_of_flow(p) {
                            item_ids.push(FlexChild::Pseudo {
                                owner: Some(owner),
                                before,
                            });
                        }
                    }
                }
            }
            FlowItem::Node(cid) => match &ctx.doc.nodes[cid.0].kind {
                NodeKind::Element(_) => {
                    if let Some(st) = ctx.styles.get(&cid) {
                        let used = used_display(ctx.doc, cid, st);
                        if used != Display::None {
                            flush_text_run(
                                ctx.doc,
                                ctx.styles,
                                host_style,
                                &mut text_run,
                                &mut item_ids,
                            );
                            if !is_out_of_flow(st) {
                                item_ids.push(FlexChild::Node(cid));
                            }
                        }
                    }
                }
                NodeKind::Text(_) => text_run.push(flow),
                _ => {}
            },
        }
    }
    if let Some(p) = host_style.after_block.as_deref()
        && p.display != Display::None
        && !is_out_of_flow(p)
        && host_style.after_content.is_some()
    {
        if p.display == Display::Contents {
            text_run.push(FlowItem::Pseudo {
                owner: dom_id,
                before: false,
            });
            flush_text_run(ctx.doc, ctx.styles, host_style, &mut text_run, &mut item_ids);
        } else {
            flush_text_run(ctx.doc, ctx.styles, host_style, &mut text_run, &mut item_ids);
            item_ids.push(FlexChild::Pseudo {
                owner: None,
                before: false,
            });
        }
    } else {
        flush_text_run(ctx.doc, ctx.styles, host_style, &mut text_run, &mut item_ids);
    }
    let order = |item: &FlexChild| match item {
        FlexChild::Node(id) => ctx.styles.get(id).map_or(0, |style| style.order),
        FlexChild::TextRun(_) => 0,
        FlexChild::Pseudo { .. } => item
            .generated(ctx.styles, host_style)
            .map_or(0, |(style, _)| style.order),
    };
    if item_ids.iter().any(|item| order(item) != 0) {
        item_ids.sort_by_key(order);
    }
    item_ids
}

fn layout_flex_children(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    pos_cb: Rect,
    definite_height: Option<f32>,
    containing_height:f32,
) -> f32 {
    let Some(dom_id) = ln.dom_node else {
        return 0.0;
    };
    let is_row = matches!(ln.style.flex_direction,FlexDirection::Row | FlexDirection::RowReverse);
    let item_ids = collect_box_flow_children(ctx, dom_id, &ln.style);
    if item_ids.is_empty() {
        return 0.0;
    }
    if is_row {
        row::arrange(ctx,ln,item_ids,pos_cb,definite_height,containing_height)
    } else {
        column::arrange(ctx,ln,item_ids,pos_cb,definite_height,containing_height)
    }
}

// ============================================================================
// CSS Grid Formatting Context
// ============================================================================

fn layout_grid_item(
    ctx: &mut LayoutSession<'_, '_>, parent: &ComputedStyle, item: &mut LayoutNode,
    x: f32, y: f32, width: f32, cb: Rect,
) {
    let justify = item.style.justify_self.unwrap_or(parent.justify_items);
    let auto_left = item.style.margin_left.is_auto();
    let auto_right = item.style.margin_right.is_auto();
    let is_table = matches!(
        item.style.display,
        Display::Table | Display::InlineTable
    );
    if (justify != AlignItems::Stretch || auto_left || auto_right)
        && item.style.width.is_auto()
        && !item.style.width_intrinsic.is_intrinsic()
        && !is_table
    {
        item.style.width_intrinsic = IntrinsicSize::FitContent;
    }
    // A stretched auto-width table fills the grid area instead of
    // shrink-to-fitting its percentage columns (Chrome 159: two 1fr tracks
    // of 600px give the table 300px, not 200px). `layout_table_children`
    // takes the table width from the style, so expose the area width for the
    // duration of the item layout only. An explicit table width, a width
    // intrinsic or `table-layout: fixed` (whose algorithm only applies to a
    // definite width) keeps its own sizing; non-stretched items shrink-to-fit.
    let stretched_table_width = (justify == AlignItems::Stretch
        && !auto_left
        && !auto_right
        && is_table
        && !item.style.table_fixed
        && item.style.width.is_auto()
        && !item.style.width_intrinsic.is_intrinsic())
    .then(|| {
        let (pad, bdr, mar) = resolve_edges(&item.style, width);
        let outer = (width - mar.horizontal()).max(0.0);
        if item.style.box_sizing == BoxSizing::BorderBox {
            // `style.width` is the border box, so the table fills the area.
            outer
        } else {
            (outer - pad.horizontal() - bdr.horizontal()).max(0.0)
        }
    });
    let saved_width = stretched_table_width
        .map(|w| std::mem::replace(&mut item.style.width, LengthVal::Px(w)));
    item.bfc_item = true;
    layout_block(ctx, item, x, y, width, cb);
    if let Some(old) = saved_width {
        item.style.width = old;
    }
    let gap = (width - item.dims.margin_box().width).max(0.0);
    let offset = match (auto_left, auto_right) {
        (true, true) => gap * 0.5,
        (true, false) => gap,
        (false, true) => 0.0,
        _ if justify == AlignItems::Center => gap * 0.5,
        _ if justify == AlignItems::FlexEnd => gap,
        _ => 0.0,
    };
    if offset > 0.01 { item.translate_subtree(offset, 0.0); }
}

mod grid;
use grid::layout_grid_children;
mod vertical;

mod table;
mod line_box;
mod generated;
mod multicol;
use line_box::{Placement, Strut};
mod column;
mod row;
mod flex_align;
#[cfg(test)]
mod sizing_tests;
use table::layout_table_children;

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        if is_css_collapsible_ws(ch) {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn apply_text_transform<'a>(s: &'a str, tt: TextTransform) -> std::borrow::Cow<'a, str> {
    use std::borrow::Cow;
    match tt {
        TextTransform::None => Cow::Borrowed(s),
        TextTransform::Uppercase => Cow::Owned(s.to_uppercase()),
        TextTransform::Lowercase => Cow::Owned(s.to_lowercase()),
        TextTransform::Capitalize => {
            let mut out = String::with_capacity(s.len());
            let mut cap_next = true;
            for ch in s.chars() {
                if ch.is_whitespace() {
                    cap_next = true;
                    out.push(ch);
                } else if cap_next {
                    for u in ch.to_uppercase() {
                        out.push(u);
                    }
                    cap_next = false;
                } else {
                    out.push(ch);
                }
            }
            Cow::Owned(out)
        }
    }
}

#[cfg(test)]
mod overlay_and_scroll_tests {
    use super::*;
    use ferrum_html::parse_html;
    fn layout_for(html: &str, css: &str, w: f32, h: f32) -> (ferrum_html::Document, LayoutTree) {
        let doc = parse_html(html);
        let styles = compute_styles(
            &doc,
            &[parse_stylesheet(css)],
            MediaViewport {
                width: w,
                height: h,
                ..Default::default()
            },
            &InteractionState::default(),
        );
        let mut fonts = FontSystem::new();
        let images = HashMap::new();
        let tree = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: w,
            viewport_h: h,
        });
        (doc, tree)
    }

    #[test]
    fn ua_form_control_intrinsic_sizes_match_blink() {
        let (doc, tree) = layout_for(
            r#"<body>
                <input id="i">
                <input id="i10" size="10">
                <input id="i20f" style="font-size:20px">
                <input id="ipad" style="padding:5px 7px">
                <input id="sub" type="submit" value="Submit">
                <button id="btn">Go</button>
                <button id="btn20" style="font-size:20px">Go</button>
                <button id="btnlh" style="line-height:30px">Go</button>
                <button id="btnlh10" style="line-height:10px;padding:0;border:0">Go</button>
                <button id="btnlh10o" style="line-height:10px;padding:0;border:0;outline:1px solid">Go</button>
                <button id="btnpad" style="padding:5px 7px">Go</button>
                <textarea id="ta"></textarea>
                <textarea id="ta30" cols="30"></textarea>
                <textarea id="ta4" rows="4"></textarea>
                <select id="sel"><option>One</option><option>Two</option></select>
                <select id="s12" style="font-size:12px"><option>One</option></select>
                <select id="s16" style="font-size:16px"><option>One</option></select>
                <select id="s20" style="font-size:20px"><option>One</option></select>
                <select id="s24" style="font-size:24px"><option>One</option></select>
            </body>"#,
            "body{margin:0} input,textarea,select{display:block}",
            800.,
            600.,
        );
        let dims = |id: &str| {
            let r = tree.node_bounds[&doc.get_element_by_id(id).unwrap()];
            (r.width, r.height)
        };
        let exact = |id: &str, w: f32, h: f32| {
            let (gw, gh) = dims(id);
            assert!((gw - w).abs() < 0.01 && (gh - h).abs() < 0.01, "{id}: {gw}x{gh}, expected {w}x{h}");
        };
        exact("i", 177., 21.);
        exact("i10", 107., 21.);
        exact("i20f", 251., 29.);
        exact("ipad", 187., 29.);
        exact("ta", 168., 36.);
        exact("ta30", 241., 36.);
        exact("ta4", 168., 66.);
        let (sub_w, sub_h) = dims("sub");
        assert!((sub_w - 57.5).abs() < 0.6 && (sub_h - 21.).abs() < 0.01, "submit: {sub_w}x{sub_h}");
        let near = |id: &str, w: f32, h: f32| {
            let (gw, gh) = dims(id);
            assert!((gw - w).abs() < 0.6, "{id}: width {gw}, expected {w}");
            assert!((gh - h).abs() < 0.55, "{id}: height {gh}, expected {h}");
        };
        let (sel_w, sel_h) = dims("sel");
        assert!((sel_w - 48.).abs() < 0.6 && (sel_h - 19.).abs() < 0.01, "select: {sel_w}x{sel_h}");
        near("btn", 33.8, 21.);
        near("btn20", 42.69, 29.);
        near("btnlh", 33.8, 36.);
        exact("btnlh10", dims("btnlh10").0, 10.);
        let (o_w, o_h) = dims("btnlh10o");
        assert!((o_h - 10.).abs() < 0.01, "outline must not change button height: {o_h}");
        assert!((o_w - dims("btnlh10").0).abs() < 0.01, "outline must not change button width: {o_w}");
        near("btnpad", 35.8, 29.);
        near("s12", 45., 18.);
        near("s16", 53., 21.);
        near("s20", 60., 26.);
        near("s24", 68., 31.);
    }

    #[test]
    fn absolute_child_uses_positioned_inline_fragments_and_parent_offset() {
        let (doc, tree) = layout_for(
            r#"<div><span><span id="anchor"><i id="popup"></i></span></span></div>"#,
            "body{margin:0}div{padding:30px 20px;line-height:20px}
             #anchor{position:relative;top:7px;left:4px}
             #popup{position:absolute;display:inline-block;left:3px;top:2px;width:100px;height:100px}",
            400., 300.,
        );
        let r = tree.node_bounds[&doc.get_element_by_id("popup").unwrap()];
        assert_eq!((r.x, r.y, r.width, r.height), (27., 39., 100., 100.));
    }

    #[test]
    fn absolute_flex_children_center_their_margin_box_even_when_it_overflows() {
        for width in [320., 640.] {
            let (doc, tree) = layout_for(
                r#"<div><span><i id="center"></i><i id="inset"></i></span></div>"#,
                "body{margin:0}
                 div,span{display:flex;justify-content:center;align-items:center}
                 div{position:relative;height:40px}
                 i{position:absolute;width:80px;height:40px;margin:2px 6px 6px 2px}
                 #inset{left:20px;margin:0}",
                width, 300.,
            );
            let rect = |id| tree.node_bounds[&doc.get_element_by_id(id).unwrap()];
            assert_eq!((rect("center").x, rect("center").y), (width / 2. - 42., -2.));
            assert_eq!((rect("inset").x, rect("inset").y), (20., 0.));
        }
    }

    #[test]
    fn block_static_position_follows_the_inline_line_without_breaking_it() {
        let (doc, tree) = layout_for(
            r#"<div><b></b><span id="target"></span><b id="next"></b></div>"#,
            "body{margin:0}div{position:relative;line-height:0}
             b,#target{width:100px;height:50px} b{display:inline-block}
             #target{display:block;position:absolute}",
            400., 300.,
        );
        let pos = |id| tree.node_bounds[&doc.get_element_by_id(id).unwrap()];
        assert_eq!((pos("target").x, pos("target").y), (0., 50.));
        assert_eq!((pos("next").x, pos("next").y), (100., 0.));
    }

    #[test]
    fn an_intrinsic_cross_size_does_not_stretch_like_an_auto_size() {
        for mode in ["flex", "grid"] {
            let (doc, tree) = layout_for(
                r#"<div><span id="item"></span></div>"#,
                &format!("body{{margin:0}}div{{display:{mode};height:100px;width:100px}}
                          #item{{height:max-content;width:100px}}"),
                400., 300.,
            );
            let r = tree.node_bounds[&doc.get_element_by_id("item").unwrap()];
            assert_eq!(r.height, 0., "{mode}");
        }
    }

    #[test]
    fn heading_inherits_unitless_line_height_and_preserves_following_positions() {
        let (doc, tree) = layout_for(
            r#"<main><div>Section</div><h1 id="title">Layout</h1><div id="after"></div></main>"#,
            "body{margin:0;font:16px/1.5 Arial}main{margin:48px 0 0 72px;width:900px}
             h1{font-size:32px;margin:8px 0 22px}#after{width:800px;height:48px}",
            1308., 748.,
        );
        let rect = |id| tree.node_bounds[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(rect("title").height, 48.);
        let after = rect("after");
        assert_eq!((after.x, after.y, after.width, after.height), (72., 150., 800., 48.));
    }

    #[test]
    fn positioned_generated_text_has_intrinsic_width_and_visual_offsets() {
        let (_, tree) = layout_for(
            "<div id=box>word</div>",
            "body{margin:0} #box{position:relative;width:240px;height:64px;line-height:24px}
             #box::before{content:'mark';position:relative;left:5px;top:3px}
             #box::after{content:'next';position:absolute;right:13px;top:3px;height:36px;z-index:2}",
            400., 300.,
        );
        fn find<'a>(node: &'a LayoutNode, text: &str) -> Option<&'a TextRun> {
            node.text_runs.iter().find(|run| run.text == text)
                .or_else(|| node.children.iter().find_map(|n| find(n, text)))
        }
        let marker = find(&tree.root, "mark").unwrap();
        let label = find(&tree.root, "word").unwrap();
        let arrow = find(&tree.root, "next").unwrap();
        assert!((marker.rect.x - 5.).abs() < 0.1);
        assert!((marker.baseline_y - label.baseline_y - 3.).abs() < 0.1);
        assert!(arrow.rect.width > 0.);
        assert!((arrow.rect.right() - 227.).abs() < 0.1, "{:?}", arrow.rect);
    }

    #[test]
    fn auto_insets_use_the_origin_of_the_correct_inline_line() {
        let (doc, tree) = layout_for(
            r#"<div id="bar"><span><i id="check"></i><b></b></span><br><b></b><i id="badge"></i></div>
               <div id="empty"><i id="alone"></i></div>"#,
            "body{margin:0} #bar{position:relative;width:200px;line-height:36px;padding:3px 14px;border:3px solid}
             b{display:inline-block;width:80px;height:20px;vertical-align:top}
             i{position:absolute;width:8px;height:8px}
             #empty{position:relative}",
            400., 300.,
        );
        let rect = |id| tree.node_bounds[&doc.get_element_by_id(id).unwrap()];
        let check = rect("check");
        let badge = rect("badge");
        assert!((check.x - 17.).abs() < 0.1 && (check.y - 6.).abs() < 0.1, "{check:?}");
        assert!((badge.x - 97.).abs() < 0.1 && (badge.y - 42.).abs() < 0.1, "{badge:?}");
        assert_eq!(rect("empty").height, 0., "an abspos marker must not create a line");
        assert_eq!(rect("alone").y, rect("empty").y);
    }

    #[test]
    fn environment_insets_and_logical_padding_constrain_the_content_box() {
        let (doc, tree) = layout_for(
            r#"<div id="bar"><div id="text">Example</div></div>"#,
            "body{margin:0;--start:env(safe-area-inset-left);--end:env(safe-area-inset-right)}
             #bar{width:100%;max-width:1024px;margin:0 auto;box-sizing:border-box;
                padding-inline-start:max(22px,var(--start));padding-inline-end:max(22px,var(--end))}",
            1308., 748.,
        );
        let r = tree.node_bounds[&doc.get_element_by_id("text").unwrap()];
        assert_eq!((r.x, r.width), (164., 980.));
    }

    #[test]
    fn fixed_and_sticky_viewport_rects_tracks_overlays_and_expands_filter_halo() {
        let (_, tree) = layout_for(
            "<div class='hdr'></div><div class='wrap'><div class='stk'></div><div class='body'></div></div>",
            "body{margin:0}\
             .hdr{position:fixed;top:0;left:0;width:400px;height:40px;box-shadow:0 2px 4px #000}\
             .wrap{padding-top:80px;height:800px}\
             .stk{position:sticky;top:40px;width:400px;height:30px}\
             .body{height:700px}",
            400.0,
            300.0,
        );
        let rects = tree
            .fixed_and_sticky_viewport_rects(0.0, 120.0, None)
            .expect("non-filtered fixed/sticky rects");
        assert!(!rects.is_empty());
        assert!(
            rects.iter().any(|r| r.y <= 1.0 && r.bottom() >= 70.0),
            "expected merged rect covering fixed header + active sticky banner, got {rects:?}"
        );

        let (_, filtered_tree) = layout_for(
            "<div class='hdr'></div><div style='height:800px'></div>",
            "body{margin:0}.hdr{position:fixed;top:0;left:0;width:400px;height:40px;filter:blur(4px)}",
            400.0,
            300.0,
        );
        let filtered_rects = filtered_tree
            .fixed_and_sticky_viewport_rects(0.0, 60.0, None)
            .expect("fixed element with CSS filter must expand its dirty rect, not bail out");
        assert!(
            filtered_rects
                .iter()
                .any(|r| r.x <= 0.0 && r.right() >= 400.0 && r.y <= 0.0 && r.bottom() >= 50.0),
            "blur(4px) halo must expand the fixed header rect beyond 40px, got {filtered_rects:?}"
        );
    }

    #[test]
    fn fixed_sticky_rects_skip_transparent_full_viewport_wrapper() {
        let (_, tree) = layout_for(
            "<div class='overlay'><div class='dlg'>dialog</div></div><div style='height:900px'></div>",
            "body{margin:0}             .overlay{position:fixed;left:0;top:0;width:400px;height:300px}             .dlg{position:absolute;left:110px;top:90px;width:140px;height:80px;background:#fff}",
            400.0,
            300.0,
        );
        let rects = tree
            .fixed_and_sticky_viewport_rects(0.0, 0.0, None)
            .expect("rects");
        assert!(
            !rects.iter().any(|r| r.x <= 1.0 && r.y <= 1.0 && r.right() >= 399.0 && r.bottom() >= 299.0),
            "transparent full-viewport wrapper must not become a full-viewport dirty rect: {rects:?}"
        );
        assert!(
            rects.iter().any(|r| r.x <= 112.0 && r.right() >= 248.0 && r.y <= 92.0 && r.bottom() >= 168.0),
            "painted dialog descendant must still be included: {rects:?}"
        );
    }

    #[test]
    fn floated_before_pseudo_aspect_spacer_does_not_push_inline_image_below_box() {
        let (doc, tree) = layout_for(
            "<div id='cell' class='box'><label><img id='tile' src='x'></label></div>",
            "body{margin:0}             .box{position:relative;width:105px;height:100px;box-sizing:border-box;overflow:hidden;padding:1px}             .box:before{content:'';display:block;padding-top:100%;float:left}             .box img{display:inline-block;width:100px;height:100px}",
            400.0,
            300.0,
        );
        let cell = doc.get_element_by_id("cell").unwrap();
        let tile = doc.get_element_by_id("tile").unwrap();
        let cell_rect = tree.node_bounds[&cell];
        let tile_rect = tree.node_bounds[&tile];
        assert!(
            tile_rect.y < cell_rect.y + 12.0,
            "inline tile must stay at the top of its overflow:hidden box: cell={cell_rect:?} tile={tile_rect:?}"
        );
        assert!(
            tile_rect.bottom() <= cell_rect.bottom() + 2.0,
            "tile must not be clipped below the box: cell={cell_rect:?} tile={tile_rect:?}"
        );
    }

    #[test]
    fn flex_item_contains_floated_before_pseudo_aspect_spacer() {
        let (doc, tree) = layout_for(
            "<div id='grid'><div id='box'><div id='img'></div></div></div>",
            "body{margin:0}             #grid{display:flex;flex-direction:row;flex-wrap:wrap;width:315px}             #box{position:relative;flex-grow:1;width:100px;height:auto;flex-basis:30%;box-sizing:border-box;margin:2.5px}             #box:before{content:'';display:block;padding-top:100%;float:left}             #img{width:100%;height:100%;background-size:cover}",
            800.0, 600.0,
        );
        let cell = doc.get_element_by_id("box").unwrap();
        let img = doc.get_element_by_id("img").unwrap();
        let box_rect = tree.node_bounds[&cell];
        let img_rect = tree.node_bounds[&img];
        assert!(box_rect.height > 80.0, "flex item must contain its floated ::before height: {box_rect:?}");
        assert!(img_rect.height > 80.0, "tile image height must follow the flex item: {img_rect:?}");
    }

    #[test]
    fn video_overlay_geometry_allows_rounded_parent_and_rejects_transform_filter_opacity() {
        let vp = Rect {
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 600.0,
        };
        let (doc, tree) = layout_for(
            "<div class='player'><video id='ok'></video></div>\
             <video id='xf'></video>\
             <video id='fl'></video>\
             <video id='op'></video>",
            "body{margin:0}\
             .player{width:320px;height:180px;overflow:hidden;border-radius:12px}\
             video{display:block;width:320px;height:180px}\
             #xf{transform:scale(0.95)}\
             #fl{filter:blur(2px)}\
             #op{opacity:0.5}",
            800.0,
            600.0,
        );
        let ok_id = doc.get_element_by_id("ok").unwrap();
        let (dst, clip) = tree
            .video_overlay_geometry(ok_id, (1280, 720), vp, 0.0, 0.0, 1.0, None)
            .expect("video inside rounded overflow:hidden player must be GPU-eligible");
        assert!((dst.width - 320.0).abs() < 1.0 && (dst.height - 180.0).abs() < 1.0);
        assert!(clip.width >= 319.0 && clip.height >= 179.0);

        for bad in ["xf", "fl", "op"] {
            let id = doc.get_element_by_id(bad).unwrap();
            assert!(
                tree.video_overlay_geometry(id, (1280, 720), vp, 0.0, 0.0, 1.0, None)
                    .is_none(),
                "video #{bad} must reject GPU overlay and fall back to CPU RGBA"
            );
        }
    }

    #[test]
    fn clearfix_after_pseudo_grows_parent_and_clears_float() {
        let (doc, tree) = layout_for(
            "<div id='header' class='cw'><form id='form'></form></div><div id='after'></div>",
            "body{margin:0}.cw:after{content:'';display:block;clear:both}\
             #form{float:left;width:100px;height:80px}#after{height:10px}",
            400.0,
            300.0,
        );
        let header = tree.node_bounds[&doc.get_element_by_id("header").unwrap()];
        let after = tree.node_bounds[&doc.get_element_by_id("after").unwrap()];
        assert!(header.height >= 79.5, "clearfix parent must contain float: {header:?}");
        assert!(after.y >= 79.5, "following block must clear the float: {after:?}");
    }

    #[test]
    fn float_inside_inline_element_wraps_text_and_is_laid_out() {
        let (doc, tree) = layout_for(
            "<div id='parent'><a href='#'><img id='img' src='x' width='400' height='100'></a>\
             word word word word word word word word word word</div>",
            "body{margin:0}#parent{width:300px;line-height:20px}\
             #img{float:right;max-width:100px;max-height:50px;padding-left:10px;padding-bottom:4px}",
            400.0,
            300.0,
        );
        let parent = tree.node_bounds[&doc.get_element_by_id("parent").unwrap()];
        let img = tree.node_bounds[&doc.get_element_by_id("img").unwrap()];
        assert!(img.width >= 100.0 && img.width <= 111.0, "max-width image size: {img:?}");
        assert!(img.height > 20.0 && img.height <= 60.0, "image must have layout height: {img:?}");
        assert!(img.x > parent.x + 100.0, "floated image must be at right edge: {img:?}");
        assert!(parent.height > 40.0, "text must wrap around the floated image: {parent:?}");
    }

    #[test]
    fn block_strut_sizes_line_with_smaller_inline_line_height() {
        let (doc, tree) = layout_for(
            "<div id='p'><span id='s'>Hello</span></div><div id='q'>Hello</div>",
            "body{margin:0}#p{line-height:50px;font-size:20px;width:200px}\
             #s{line-height:20px}#q{line-height:50px;font-size:20px;width:200px}",
            400.0,
            300.0,
        );
        let p = tree.node_bounds[&doc.get_element_by_id("p").unwrap()];
        let q = tree.node_bounds[&doc.get_element_by_id("q").unwrap()];
        assert!(p.height > 45.0, "block strut must size the line: {p:?}");
        assert!(q.height > 45.0, "direct text uses the block line-height: {q:?}");
    }

    #[test]
    fn form_controls_use_min_width_and_abs_stretch_height() {
        let (doc, tree) = layout_for(
            "<div id='wrap'><input id='btn' type='submit' value=''></div>\
             <select id='sel'><option>All Regions</option></select>",
            "body{margin:0}\
             #wrap{position:relative;width:590px;height:44px;border:1px solid #000;box-sizing:border-box}\
             #btn{position:absolute;top:0;bottom:0;right:2px;height:auto;min-height:1.8em;\
                  width:1em;min-width:26px;padding:0 .64em;border:none;font-size:18px;box-sizing:content-box;\
                  margin-top:-1px;margin-bottom:-1px}\
             #sel{display:block;height:auto;line-height:31.68px;font-size:14.4px;width:203px;border:none}",
            800.0,
            600.0,
        );
        let btn = tree.node_bounds[&doc.get_element_by_id("btn").unwrap()];
        let sel = tree.node_bounds[&doc.get_element_by_id("sel").unwrap()];
        assert!((btn.width - 49.04).abs() < 1.0, "min-width must size submit input: {btn:?}");
        assert!((btn.height - 44.0).abs() < 1.0, "abs top/bottom must stretch input: {btn:?}");
        assert!((sel.height - 31.68).abs() < 1.0, "tall line-height must size select: {sel:?}");
    }

    #[test]
    fn br_resets_max_content_line_width() {
        let (doc, tree) = layout_for(
            "<div id='a'>Hello<br>World</div><div id='b' style='white-space:nowrap'>Hello</div><div id='c' style='white-space:nowrap'>World</div>",
            "body{margin:0;width:600px;font-size:20px}#a,#b,#c{display:inline-block}",
            600.0,
            300.0,
        );
        let a = tree.node_bounds[&doc.get_element_by_id("a").unwrap()];
        let b = tree.node_bounds[&doc.get_element_by_id("b").unwrap()];
        let c = tree.node_bounds[&doc.get_element_by_id("c").unwrap()];
        assert!(
            a.width <= b.width.max(c.width) + 1.5,
            "max-content width must be the widest line, not the sum: a={a:?} b={b:?} c={c:?}"
        );
        assert!(a.width >= b.width.min(c.width) - 1.5, "widest line must size the box: {a:?}");
    }

    #[test]
    fn flex_shrink_respects_grid_min_width_columns() {
        let (doc, tree) = layout_for(
            "<div id='row'><div id='promo'>Promo</div>             <div id='c1'><div id='g1'><div class='item'>Категории</div></div></div>             <div id='c2'><div id='g2'><div class='item'>A</div><div class='item'>B</div><div class='item'>C</div><div class='item'>D</div></div></div></div>",
            "body{margin:0}#row{display:flex;justify-content:space-between;width:970px;padding:0 8px;box-sizing:border-box}             #c1,#c2{display:flex}#g1{display:grid;grid-template-columns:auto;gap:36px 72px}             #g2{display:grid;grid-template-columns:repeat(2,1fr);gap:36px 72px}             .item{min-width:280px}",
            1000.0,
            300.0,
        );
        let c1 = tree.node_bounds[&doc.get_element_by_id("c1").unwrap()];
        let c2 = tree.node_bounds[&doc.get_element_by_id("c2").unwrap()];
        let promo = tree.node_bounds[&doc.get_element_by_id("promo").unwrap()];
        assert!(c1.width >= 279.5, "single grid column must keep min-width 280: {c1:?}");
        assert!(c2.width >= 631.5, "two 280px columns + 72px gap must keep 632: {c2:?}");
        assert!(promo.width > 0.0 && promo.width < 80.0, "promo column absorbs shrink: {promo:?}");
        assert!(promo.x + promo.width <= c1.x + 0.5 && c1.x + c1.width <= c2.x + 0.5, "columns must not overlap");
    }

    #[test]
    fn centered_flex_dialog_ignores_cyclic_input_min_width() {
        let (doc, tree) = layout_for(
            "<div id='overlay'><div class='popup'><div class='content'>             <div id='box'><input id='inp'></div></div></div></div>",
            "body{margin:0}             #overlay{position:fixed;inset:0;display:flex;align-items:center;justify-content:center}             .popup{display:flex;flex-direction:column;position:relative;overflow:hidden}             .content{display:flex;flex-direction:column}             #box{display:flex;flex-direction:column;min-width:380px;padding:20px 8px 8px;box-sizing:border-box}             #inp{width:100%;min-width:calc(100% + 32px);box-sizing:border-box}",
            800.0,
            600.0,
        );
        let dialog = tree.node_bounds[&doc.get_element_by_id("box").unwrap()];
        assert!((dialog.width - 380.0).abs() < 1.0, "dialog must shrink to min-width, got {dialog:?}");
        assert!((dialog.x - 210.0).abs() < 1.0, "dialog must be centered, got {dialog:?}");
    }

    #[test]
    fn rtl_inline_layout_reorders_words_visually_and_keeps_ltr_runs_intact() {
        let (doc, tree) = layout_for(
            "<p id='ar' dir='rtl'>مرحبا بالعالم</p>\
             <p id='mix' dir='rtl'>اضغط Ctrl + D للبحث</p>",
            "body{margin:0;width:500px;font-size:16px} p{margin:0}",
            500.0,
            300.0,
        );
        fn runs_for<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a [TextRun]> {
            if node.dom_node == Some(id) {
                return Some(&node.text_runs);
            }
            node.children.iter().find_map(|c| runs_for(c, id))
        }
        let ar_id = doc.get_element_by_id("ar").unwrap();
        let ar_runs = runs_for(&tree.root, ar_id).expect("ar paragraph runs");
        let w1 = ar_runs.iter().find(|r| r.text == "مرحبا").expect("first Arabic word");
        let w2 = ar_runs.iter().find(|r| r.text == "بالعالم").expect("second Arabic word");
        assert!(
            w1.rect.x > w2.rect.x,
            "first logical Arabic word must appear to the RIGHT of the second: w1={:?} w2={:?}",
            w1.rect,
            w2.rect
        );

        let mix_id = doc.get_element_by_id("mix").unwrap();
        let mix_runs = runs_for(&tree.root, mix_id).expect("mixed paragraph runs");
        let first_ar = mix_runs.iter().find(|r| r.text == "اضغط").unwrap();
        let ctrl = mix_runs.iter().find(|r| r.text == "Ctrl").unwrap();
        let plus = mix_runs.iter().find(|r| r.text == "+").unwrap();
        let d_key = mix_runs.iter().find(|r| r.text == "D").unwrap();
        let last_ar = mix_runs.iter().find(|r| r.text == "للبحث").unwrap();
        // Visual Left-to-Right order: للبحث  Ctrl + D  اضغط
        assert!(
            last_ar.rect.x < ctrl.rect.x
                && ctrl.rect.x < plus.rect.x
                && plus.rect.x < d_key.rect.x
                && d_key.rect.x < first_ar.rect.x,
            "expected visual order [للبحث, Ctrl, +, D, اضغط], got xs: last={} ctrl={} plus={} d={} first={}",
            last_ar.rect.x,
            ctrl.rect.x,
            plus.rect.x,
            d_key.rect.x,
            first_ar.rect.x
        );
    }

    #[test]
    fn cjk_and_thai_wrap_cleanly_without_splitting_combining_marks() {
        // CJK sentence with kinsoku punctuation must wrap across multiple lines inside narrow box
        // and never start a line with closing punctuation `。` or `，`.
        let (doc, tree) = layout_for(
            "<p id='zh'>点击地址栏左侧的图标，即可管理所有网站的数据。</p>\
             <p id='ja'>ブックマークと履歴の設定を管理します。</p>\
             <p id='th'>การตั้งค่าภาษาไทยและข้อมูลเว็บไซต์ทั้งหมดสำหรับการใช้งาน</p>",
            "body{margin:0;width:120px;font-size:16px} p{margin:0;width:120px}",
            200.0,
            600.0,
        );
        fn runs_for<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a [TextRun]> {
            if node.dom_node == Some(id) {
                return Some(&node.text_runs);
            }
            node.children.iter().find_map(|c| runs_for(c, id))
        }

        let zh_runs = runs_for(&tree.root, doc.get_element_by_id("zh").unwrap()).unwrap();
        let zh_ys: std::collections::BTreeSet<i32> =
            zh_runs.iter().map(|r| r.rect.y.round() as i32).collect();
        assert!(zh_ys.len() >= 2, "Chinese paragraph must wrap onto multiple lines: {zh_ys:?}");
        for run in zh_runs {
            assert!(
                !run.text.starts_with('，') && !run.text.starts_with('。'),
                "kinsoku closing punctuation must not start a unit: {:?}",
                run.text
            );
        }

        let ja_runs = runs_for(&tree.root, doc.get_element_by_id("ja").unwrap()).unwrap();
        let ja_ys: std::collections::BTreeSet<i32> =
            ja_runs.iter().map(|r| r.rect.y.round() as i32).collect();
        assert!(ja_ys.len() >= 2, "Japanese paragraph must wrap onto multiple lines: {ja_ys:?}");
        for run in ja_runs {
            assert!(
                !run.text.starts_with('ッ') && !run.text.starts_with('ー') && !run.text.starts_with('。'),
                "Japanese small kana / chouonpu / period must stay attached: {:?}",
                run.text
            );
        }

        let th_runs = runs_for(&tree.root, doc.get_element_by_id("th").unwrap()).unwrap();
        let th_ys: std::collections::BTreeSet<i32> =
            th_runs.iter().map(|r| r.rect.y.round() as i32).collect();
        assert!(th_ys.len() >= 2, "Thai paragraph must wrap onto multiple lines: {th_ys:?}");
        for run in th_runs {
            let first = run.text.chars().next().unwrap();
            let is_thai_mark = matches!(
                first as u32,
                0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E | 0x0E33
            );
            assert!(
                !is_thai_mark,
                "Thai combining mark must never be split to the start of a run: {:?}",
                run.text
            );
        }
        // Leading vowel `แ` in `และ` must stay attached to its consonant cluster.
        assert!(
            th_runs.iter().all(|r| r.text != "แ" && r.text != "เ"),
            "Thai leading vowels must not orphan from their base consonant"
        );
    }

    #[test]
    fn cjk_and_thai_min_content_width_does_not_blow_out_flex_or_table() {
        let (doc, tree) = layout_for(
            "<div id='flex'><div id='zh_item'>点击地址栏左侧的图标即可管理所有网站的数据</div></div>\
             <table id='tbl'><tr><td id='th_cell'>การตั้งค่าภาษาไทยและข้อมูลเว็บไซต์ทั้งหมด</td></tr></table>",
            "body{margin:0;width:160px;font-size:16px}\
             #flex{display:flex;width:160px}\
             #tbl{width:160px}",
            160.0,
            400.0,
        );
        let zh_item = tree.node_bounds[&doc.get_element_by_id("zh_item").unwrap()];
        let th_cell = tree.node_bounds[&doc.get_element_by_id("th_cell").unwrap()];
        assert!(
            zh_item.width <= 161.0,
            "Chinese flex item min-content must allow shrinking to container: {zh_item:?}"
        );
        assert!(
            th_cell.width <= 161.0,
            "Thai table cell min-content must allow wrapping inside container: {th_cell:?}"
        );
    }

    #[test]
    fn rtl_inline_classifies_arabic_indic_digits_as_num_and_arabic_punctuation_as_neutral() {
        // UAX #9 verification in RTL paragraphs:
        // 1. Arabic question mark `؟` is Neutral (ON): between two LTR runs (`HTTP 123` and `FTP`)
        //    it takes L (level 2) rather than splitting the LTR sequence like a strong R character.
        // 2. Arabic-Indic digits `١٢٣` are AN (level 2, LTR digit order `!direction_rtl`): unlike
        //    European digits `EN`, W7 does not rewrite `AN` to `L`, and N1 treats `AN` as `R`, so
        //    the space between `HTTP` (L) and `١٢٣` (AN) takes the RTL paragraph level (1),
        //    producing visual order `مرحبا < ؟ < ١٢٣ < HTTP`.
        let (doc, tree) = layout_for(
            "<p id='en_q' dir='rtl'>HTTP 123 ؟ FTP</p>\
             <p id='an_ar' dir='rtl'>HTTP ١٢٣ ؟ مرحبا</p>",
            "body{margin:0;width:500px;font-size:16px} p{margin:0;width:500px}",
            500.0,
            200.0,
        );
        fn runs_for<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a [TextRun]> {
            if node.dom_node == Some(id) {
                return Some(&node.text_runs);
            }
            node.children.iter().find_map(|c| runs_for(c, id))
        }

        let en_runs = runs_for(&tree.root, doc.get_element_by_id("en_q").unwrap()).unwrap();
        let e_http = en_runs.iter().find(|r| r.text == "HTTP").unwrap();
        let e_num = en_runs.iter().find(|r| r.text == "123").unwrap();
        let e_qmark = en_runs.iter().find(|r| r.text == "؟").unwrap();
        let e_ftp = en_runs.iter().find(|r| r.text == "FTP").unwrap();
        assert!(
            e_http.rect.x < e_num.rect.x
                && e_num.rect.x < e_qmark.rect.x
                && e_qmark.rect.x < e_ftp.rect.x,
            "neutral `؟` and W7 `EN` digits must stay in LTR order inside `HTTP 123 ؟ FTP`, got xs: http={} num={} qmark={} ftp={}",
            e_http.rect.x,
            e_num.rect.x,
            e_qmark.rect.x,
            e_ftp.rect.x
        );
        assert!(!e_qmark.style.direction_rtl);

        let an_runs = runs_for(&tree.root, doc.get_element_by_id("an_ar").unwrap()).unwrap();
        let http = an_runs.iter().find(|r| r.text == "HTTP").unwrap();
        let digits = an_runs.iter().find(|r| r.text == "١٢٣").unwrap();
        let qmark = an_runs.iter().find(|r| r.text == "؟").unwrap();
        let arabic = an_runs.iter().find(|r| r.text == "مرحبا").unwrap();
        assert!(
            arabic.rect.x < qmark.rect.x
                && qmark.rect.x < digits.rect.x
                && digits.rect.x < http.rect.x,
            "UAX #9 AN digits `١٢٣` must sit between `؟` and `HTTP` in RTL paragraph, got xs: arabic={} qmark={} digits={} http={}",
            arabic.rect.x,
            qmark.rect.x,
            digits.rect.x,
            http.rect.x
        );
        assert!(!digits.style.direction_rtl, "AN digits must keep level-2 LTR digit order");
        assert!(arabic.style.direction_rtl && qmark.style.direction_rtl);
    }

    #[test]
    fn cjk_and_thai_copy_and_find_preserve_unspaced_boundaries() {
        let (doc, tree) = layout_for(
            "<p id='zh'>中文测试</p>\
             <p id='zhw' style='width:38px'>中文测试</p>\
             <p id='th'>การตั้งค่าภาษาไทย</p>\
             <p id='en'>hello world</p>",
            "body{margin:0;width:400px;font-size:16px} p{margin:0 0 8px 0}",
            400.0,
            400.0,
        );
        let select_id = |id: &str| {
            let b = tree.node_bounds[&doc.get_element_by_id(id).unwrap()];
            tree.extract_selected_text((b.x, b.y), (b.right() + 2., b.bottom() - 1.))
                .0
        };
        assert_eq!(select_id("zh"), "中文测试");
        assert_eq!(select_id("zhw"), "中文测试");
        assert_eq!(select_id("th"), "การตั้งค่าภาษาไทย");
        assert_eq!(select_id("en"), "hello world");

        assert_eq!(tree.find_text_matches("中文测试").len(), 2);
        assert_eq!(tree.find_text_matches("การตั้งค่าภาษาไทย").len(), 1);
        assert_eq!(tree.find_text_matches("hello world").len(), 1);
    }

    #[test]
    fn rtl_find_in_page_and_selection_preserve_logical_order_and_highlight_geometry() {
        let (doc, tree) = layout_for(
            "<p id='ar' dir='rtl'>مرحبا بالعالم</p>",
            "body{margin:0;width:400px;font-size:16px} p{margin:0;width:400px}",
            400.0,
            200.0,
        );
        let b = tree.node_bounds[&doc.get_element_by_id("ar").unwrap()];
        let (copied, _) = tree.extract_selected_text((b.x, b.y), (b.right() + 2., b.bottom() - 1.));
        assert_eq!(copied, "مرحبا بالعالم");

        let full = tree.find_text_matches("مرحبا بالعالم");
        assert_eq!(full.len(), 1, "RTL phrase must match in logical order");
        assert!(
            full[0].continuation.is_empty(),
            "single-line RTL phrase match should merge into one rect: {:?}",
            full[0]
        );

        let head = tree.find_text_matches("مر");
        let tail = tree.find_text_matches("حبا");
        assert_eq!(head.len(), 1);
        assert_eq!(tail.len(), 1);
        // Logical start of an RTL word ("مر") sits to the RIGHT of its logical end ("حبا").
        assert!(
            head[0].rect.x > tail[0].rect.x,
            "expected RTL prefix 'مر' right of suffix 'حبا': head={:?} tail={:?}",
            head[0].rect,
            tail[0].rect
        );
    }

    #[test]
    fn rtl_inline_positioned_span_anchors_absolute_child_to_visual_text_position() {
        let (doc, tree) = layout_for(
            "<p id='p' dir='rtl'>\
               <span style='position:relative'>مرحبا\
                 <i id='left_abs' style='position:absolute;left:0;top:0;width:10px;height:10px'></i>\
                 <i id='right_abs' style='position:absolute;right:0;top:0;width:10px;height:10px'></i>\
                 <i id='auto_abs' style='position:absolute;width:10px;height:10px'></i>\
               </span> بالعالم\
             </p>",
            "body{margin:0;width:400px;font-size:16px} p{margin:0;width:400px}",
            400.0,
            200.0,
        );
        fn runs_for<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a [TextRun]> {
            if node.dom_node == Some(id) {
                return Some(&node.text_runs);
            }
            node.children.iter().find_map(|c| runs_for(c, id))
        }
        let runs = runs_for(&tree.root, doc.get_element_by_id("p").unwrap()).unwrap();
        let first = runs.iter().find(|r| r.text == "مرحبا").unwrap();
        let second = runs.iter().find(|r| r.text == "بالعالم").unwrap();
        assert!(
            first.rect.x > second.rect.right(),
            "first RTL word must sit visually right of second word: first={:?} second={:?}",
            first.rect,
            second.rect
        );

        let left_abs = tree.node_bounds[&doc.get_element_by_id("left_abs").unwrap()];
        let right_abs = tree.node_bounds[&doc.get_element_by_id("right_abs").unwrap()];
        let auto_abs = tree.node_bounds[&doc.get_element_by_id("auto_abs").unwrap()];
        assert!(
            (left_abs.x - first.rect.x).abs() < 1.5,
            "left:0 absolute child must align with visual start of 'مرحبا': abs={left_abs:?} text={:?}",
            first.rect
        );
        assert!(
            (right_abs.right() - first.rect.right()).abs() < 1.5,
            "right:0 absolute child must align with visual right of 'مرحبا': abs={right_abs:?} text={:?}",
            first.rect
        );
        assert!(
            (auto_abs.x - first.rect.x).abs() < 1.5,
            "auto-positioned absolute child after 'مرحبا' must sit at its visual trailing edge: abs={auto_abs:?} text={:?}",
            first.rect
        );
    }

    #[test]
    fn rtl_resolved_bidi_level_propagates_to_text_runs_for_shaping() {
        let (doc, tree) = layout_for(
            "<p id='ltr_in_rtl' dir='rtl'>one ( two ) three</p>\
             <p id='ar_in_rtl' dir='rtl'>مرحبا ( بالعالم )</p>",
            "body{margin:0;width:400px;font-size:16px} p{margin:0;width:400px}",
            400.0,
            200.0,
        );
        fn runs_for<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a [TextRun]> {
            if node.dom_node == Some(id) {
                return Some(&node.text_runs);
            }
            node.children.iter().find_map(|c| runs_for(c, id))
        }

        let ltr_runs = runs_for(&tree.root, doc.get_element_by_id("ltr_in_rtl").unwrap()).unwrap();
        let one = ltr_runs.iter().find(|r| r.text == "one").unwrap();
        let open = ltr_runs.iter().find(|r| r.text == "(").unwrap();
        let two = ltr_runs.iter().find(|r| r.text == "two").unwrap();
        let close = ltr_runs.iter().find(|r| r.text == ")").unwrap();
        let three = ltr_runs.iter().find(|r| r.text == "three").unwrap();
        assert!(
            one.rect.x < open.rect.x
                && open.rect.x < two.rect.x
                && two.rect.x < close.rect.x
                && close.rect.x < three.rect.x,
            "expected LTR visual order `one ( two ) three`"
        );
        for run in [one, open, two, close, three] {
            assert!(
                !run.style.direction_rtl,
                "standalone '{}' inside LTR segment of RTL paragraph must keep resolved LTR shaping",
                run.text
            );
        }

        let ar_runs = runs_for(&tree.root, doc.get_element_by_id("ar_in_rtl").unwrap()).unwrap();
        for run in ar_runs {
            assert!(
                run.style.direction_rtl,
                "token '{}' inside Arabic RTL segment must keep RTL shaping (mirroring brackets)",
                run.text
            );
        }
    }

    #[test]
    fn cjk_and_thai_preserve_nonbreaking_spaces_and_word_joiners() {
        assert_eq!(split_breakable_units("中\u{00A0}文"), vec!["中\u{00A0}文"]);
        assert_eq!(split_breakable_units("中\u{2060}文"), vec!["中\u{2060}文"]);
        assert_eq!(split_breakable_units("ก\u{00A0}ข"), vec!["ก\u{00A0}ข"]);
        assert_eq!(
            split_breakable_units("测中\u{00A0}文试"),
            vec!["测", "中\u{00A0}文", "试"]
        );

        let (doc, tree) = layout_for(
            "<p id='nbsp' style='width:24px'>中&nbsp;文</p>",
            "body{margin:0;width:100px;font-size:16px} p{margin:0}",
            100.0,
            200.0,
        );
        fn runs_for<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a [TextRun]> {
            if node.dom_node == Some(id) {
                return Some(&node.text_runs);
            }
            node.children.iter().find_map(|c| runs_for(c, id))
        }
        let runs = runs_for(&tree.root, doc.get_element_by_id("nbsp").unwrap()).unwrap();
        assert_eq!(runs.len(), 1, "中&nbsp;文 must stay one non-breakable run: {runs:?}");
        assert_eq!(runs[0].text, "中\u{00A0}文");
    }

    #[test]
    fn rtl_multiline_drag_selection_follows_rtl_line_direction() {
        let (doc, tree) = layout_for(
            "<p id='ar' dir='rtl'>مرحبا بالعالم<br>أهلا وسهلا</p>",
            "body{margin:0;width:400px;font-size:16px} p{margin:0;width:400px}",
            400.0,
            200.0,
        );
        fn runs_for<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a [TextRun]> {
            if node.dom_node == Some(id) {
                return Some(&node.text_runs);
            }
            node.children.iter().find_map(|c| runs_for(c, id))
        }
        let runs = runs_for(&tree.root, doc.get_element_by_id("ar").unwrap()).unwrap();
        assert_eq!(runs.len(), 4);
        let l1_right = runs[0].rect.right();
        let l1_y = runs[0].rect.y + runs[0].rect.height * 0.5;
        let l2_left = runs[3].rect.x;
        let l2_y = runs[3].rect.y + runs[3].rect.height * 0.5;

        // Dragging from right edge of line 1 to left edge of line 2 selects the entire RTL paragraph.
        let (copied, rects) = tree.extract_selected_text((l1_right, l1_y), (l2_left, l2_y));
        assert_eq!(copied, "مرحبا بالعالم\nأهلا وسهلا");
        assert_eq!(rects.len(), 4);

        // Reverse drag (left edge of line 2 up to right edge of line 1) selects the same full text.
        let (rev, rev_rects) = tree.extract_selected_text((l2_left, l2_y), (l1_right, l1_y));
        assert_eq!(rev, "مرحبا بالعالم\nأهلا وسهلا");
        assert_eq!(rev_rects.len(), 4);

        // Partial multi-line RTL drag from the second word on line 1 to the first word on line 2.
        let l1_w2_mid = runs[1].rect.x + runs[1].rect.width * 0.5;
        let l2_w1_mid = runs[2].rect.x + runs[2].rect.width * 0.5;
        let (part, _) = tree.extract_selected_text((l1_w2_mid, l1_y), (l2_w1_mid, l2_y));
        assert_eq!(part, "بالعالم\nأهلا");

        // Tight cross-line RTL drag (near bottom of line 1 to near top of line 2) must not collapse
        // into a single-line box or invert start/end endpoints.
        let (tight, _) = tree.extract_selected_text(
            (l1_right, runs[0].rect.bottom() - 2.0),
            (l2_left, runs[3].rect.y + 2.0),
        );
        assert_eq!(tight, "مرحبا بالعالم\nأهلا وسهلا");
    }

    #[test]
    fn mixed_direction_word_splits_at_bidi_boundaries_before_line_reordering() {
        let (doc, tree) = layout_for(
            "<p id='p' dir='ltr'><span style='position:relative'>abcאבג\
               <i id='pop' style='position:absolute;left:0;width:8px;height:8px'></i>\
             </span> דהו</p>",
            "body{margin:0;width:400px;font-size:16px} p{margin:0;width:400px}",
            400.0,
            200.0,
        );
        fn runs_for<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a [TextRun]> {
            if node.dom_node == Some(id) {
                return Some(&node.text_runs);
            }
            node.children.iter().find_map(|c| runs_for(c, id))
        }
        let runs = runs_for(&tree.root, doc.get_element_by_id("p").unwrap()).unwrap();
        let abc = runs.iter().find(|r| r.text == "abc").unwrap();
        let heb1 = runs.iter().find(|r| r.text == "אבג").unwrap();
        let heb2 = runs.iter().find(|r| r.text == "דהו").unwrap();
        // Visual order left-to-right must be `abc`, then `דהו` (והד), then `אבג` (גבא).
        assert!(
            abc.rect.x < heb2.rect.x && heb2.rect.x < heb1.rect.x,
            "expected visual order abc < דהו < אבג, got xs: abc={} heb2={} heb1={}",
            abc.rect.x,
            heb2.rect.x,
            heb1.rect.x
        );
        assert!(!abc.style.direction_rtl);
        assert!(heb1.style.direction_rtl && heb2.style.direction_rtl);

        // Anchors for the positioned inline span must stay aligned after splitting `abcאבג`.
        let pop = tree.node_bounds[&doc.get_element_by_id("pop").unwrap()];
        assert!(
            (pop.x - abc.rect.x).abs() <= 1.0,
            "positioned child left:0 should align with span visual start: pop={pop:?} abc={:?}",
            abc.rect
        );

        // Logical order & unspaced boundary between `abc` and `אבג` stay intact for find & copy.
        assert_eq!(tree.find_text_matches("abcאבג דהו").len(), 1);
        let b = tree.node_bounds[&doc.get_element_by_id("p").unwrap()];
        let (copied, _) = tree.extract_selected_text((b.x, b.y), (b.right() + 2., b.bottom() - 1.));
        assert_eq!(copied, "abcאבג דהו");
    }

    #[test]
    fn wrapped_rtl_phrase_preserves_paragraph_bidi_context_across_soft_breaks_but_resets_on_br() {
        let (doc, tree) = layout_for(
            "<p id='soft' dir='ltr'>אבגדהוזחט 123 דהו</p>\
             <p id='hard' dir='ltr'>אבגדהוזחט<br>123 דהו</p>\
             <p id='nums' dir='ltr'>אבגדהוזחט 123 456</p>",
            "body{margin:0;width:400px;font-size:16px} p{margin:0;width:96px}",
            400.0,
            300.0,
        );
        fn runs_for<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a [TextRun]> {
            if node.dom_node == Some(id) {
                return Some(&node.text_runs);
            }
            node.children.iter().find_map(|c| runs_for(c, id))
        }

        // Soft wrap after `אבגדהוזחט`: `123` stays in the preceding RTL context (level 2),
        // so line 2 visually places `דהו` to the LEFT of `123`.
        let soft = runs_for(&tree.root, doc.get_element_by_id("soft").unwrap()).unwrap();
        let w1 = soft.iter().find(|r| r.text == "אבגדהוזחט").unwrap();
        let num = soft.iter().find(|r| r.text == "123").unwrap();
        let w2 = soft.iter().find(|r| r.text == "דהו").unwrap();
        assert!(num.rect.y > w1.rect.y + 4.0, "expected `123` to wrap onto line 2: {soft:?}");
        assert!(
            (num.rect.y - w2.rect.y).abs() < 2.0,
            "expected `123` and `דהו` on the same wrapped line: {soft:?}"
        );
        assert!(
            w2.rect.x < num.rect.x,
            "soft-wrapped `123` must inherit line 1 RTL context (דהו left of 123), got w2={} num={}",
            w2.rect.x,
            num.rect.x
        );
        assert!(w2.style.direction_rtl && !num.style.direction_rtl);

        // Explicit `<br>` starts a new UAX #9 bidi paragraph, so `123` resolves to LTR (level 0)
        // and sits to the LEFT of `דהו`.
        let hard = runs_for(&tree.root, doc.get_element_by_id("hard").unwrap()).unwrap();
        let h_num = hard.iter().find(|r| r.text == "123").unwrap();
        let h_w2 = hard.iter().find(|r| r.text == "דהו").unwrap();
        assert!(
            h_num.rect.x < h_w2.rect.x,
            "after <br>, `123` must reset to LTR paragraph dir (123 left of דהו), got num={} w2={}",
            h_num.rect.x,
            h_w2.rect.x
        );

        // Soft-wrapped line with no RTL characters of its own (`123 456`) still inherits RTL
        // paragraph context so `456` sits to the left of `123`.
        let nums = runs_for(&tree.root, doc.get_element_by_id("nums").unwrap()).unwrap();
        let n1 = nums.iter().find(|r| r.text == "123").unwrap();
        let n2 = nums.iter().find(|r| r.text == "456").unwrap();
        assert!(
            (n1.rect.y - n2.rect.y).abs() < 2.0 && n2.rect.x < n1.rect.x,
            "wrapped numeric pair after RTL word must order `456` left of `123`: {nums:?}"
        );
    }

    #[test]
    fn datalist_produces_zero_layout_boxes() {
        let mut html = String::from("<body><input list='q'><datalist id='q'>");
        for i in 0..200 {
            html.push_str(&format!("<option value='v{i}'>Option {i}</option>"));
        }
        html.push_str("</datalist><p id='p'>Visible</p></body>");
        let doc = parse_html(&html);
        let styles = compute_styles(
            &doc,
            &[],
            MediaViewport {
                width: 600.0,
                height: 400.0,
                dark_mode: false,
                reduced_motion: false,
            },
            &InteractionState::default(),
        );
        let mut fonts = FontSystem::new();
        let images = HashMap::new();
        let tree = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 600.0,
            viewport_h: 400.0,
        });
        let dl = doc.get_element_by_id("q").unwrap();
        assert!(!tree.node_bounds.contains_key(&dl));
        assert!(
            tree.node_bounds.len() < 10,
            "expected datalist options to create 0 layout boxes, got {}",
            tree.node_bounds.len()
        );
        let p = doc.get_element_by_id("p").unwrap();
        assert!(tree.node_bounds.contains_key(&p));
    }

    #[test]
    fn is_paint_only_change_compares_motion_pseudos_and_filters_by_value() {
        let doc = parse_html(
            "<body><div id='a' class='box'>A</div><div id='b' class='box'>B</div></body>",
        );
        let sheet = parse_stylesheet(
            r#"
            .box {
                color: rgb(10, 10, 10);
                transition: color 0.2s ease;
                filter: blur(2px);
            }
            .box::before { content: "pre"; display: block; width: 10px; height: 10px; }
            .box::after { content: "post"; display: block; width: 10px; height: 10px; }
            #a:hover { color: rgb(220, 20, 20); }
            #b:hover { filter: blur(6px); }
            "#,
        );
        let vp = MediaViewport {
            width: 600.0,
            height: 400.0,
            dark_mode: false,
            reduced_motion: false,
        };
        let a = doc.get_element_by_id("a").unwrap();
        let b = doc.get_element_by_id("b").unwrap();

        let base = compute_styles(&doc, std::slice::from_ref(&sheet), vp, &InteractionState::default());
        let mut hovered_a = InteractionState::default();
        hovered_a.hovered.insert(a);
        let after_a = compute_styles(&doc, std::slice::from_ref(&sheet), vp, &hovered_a);

        // Unchanged node `#b` with transition + ::before + ::after + filter must be paint-only (`true`).
        assert!(base[&b].motion.is_some());
        assert!(base[&b].before_block.is_some());
        assert!(base[&b].after_block.is_some());
        assert!(base[&b].filters.is_some());
        assert!(
            is_paint_only_change(&base[&b], &after_a[&b]),
            "unchanged node with transition/pseudos/filter must not trigger full relayout"
        );

        // `#a` changed `color` which inherited into its `::before`/`::after` blocks -> must NOT be paint-only.
        assert!(
            !is_paint_only_change(&base[&a], &after_a[&a]),
            "changed pseudo-element color must trigger relayout"
        );

        // `#b` changing its filter value must NOT be paint-only.
        let mut hovered_b = InteractionState::default();
        hovered_b.hovered.insert(b);
        let after_b = compute_styles(&doc, std::slice::from_ref(&sheet), vp, &hovered_b);
        assert!(
            !is_paint_only_change(&base[&b], &after_b[&b]),
            "changed filter must trigger relayout"
        );

        // Changing `motion` or `after_positioned` must NOT be paint-only, while identical clones ARE.
        let mut same_a = base[&a].clone();
        same_a.background_color = ferrum_css::CssColor::rgb(0, 255, 0);
        assert!(is_paint_only_change(&base[&a], &same_a));
        let mut diff_motion = base[&a].clone();
        diff_motion.motion = None;
        assert!(!is_paint_only_change(&base[&a], &diff_motion));
        assert!(is_paint_or_layer_only_change(&base[&a], &diff_motion));

        // Active-to-active transform change is layer-only; none-to-active flips containing block.
        let t_sheet = parse_stylesheet(
            "#a { transform: translateX(0px); } #a:hover { transform: translateX(12px); }",
        );
        let t0 = compute_styles(
            &doc,
            std::slice::from_ref(&t_sheet),
            vp,
            &InteractionState::default(),
        );
        let t1 = compute_styles(&doc, std::slice::from_ref(&t_sheet), vp, &hovered_a);
        assert!(!is_paint_only_change(&t0[&a], &t1[&a]));
        assert!(is_paint_or_layer_only_change(&t0[&a], &t1[&a]));
        assert!(!is_paint_or_layer_only_change(&base[&a], &t1[&a]));
        let mut with_ap = base[&a].clone();
        with_ap.after_positioned = Some(Box::new(ferrum_css::style::PositionedPseudo {
            content: "x".into(),
            top: Some(0.0),
            left: Some(0.0),
            background_color: ferrum_css::CssColor::TRANSPARENT,
            color: ferrum_css::CssColor::BLACK,
            font_family: "sans-serif".into(),
            font_size: 16.0,
            line_height: 20.0,
        }));
        assert!(is_paint_only_change(&with_ap, &with_ap.clone()));
        assert!(!is_paint_only_change(&base[&a], &with_ap));

        // Changing a `position: absolute` element between `display: inline` and `display: block`
        // keeps computed `display == Block`, but flips `original_display_inline` and must trigger relayout.
        let doc2 = ferrum_html::parse_html("<!doctype html><div>text<span id='abs'>x</span></div>");
        let sheet2 = parse_stylesheet(
            "#abs { position: absolute; display: inline; top: 0; } #abs:hover { display: block; }",
        );
        let abs = doc2.get_element_by_id("abs").unwrap();
        let before_hover = compute_styles(&doc2, std::slice::from_ref(&sheet2), vp, &InteractionState::default());
        let mut hovered_abs = InteractionState::default();
        hovered_abs.hovered.insert(abs);
        let after_hover = compute_styles(&doc2, std::slice::from_ref(&sheet2), vp, &hovered_abs);
        assert_eq!(before_hover[&abs].display, Display::Block);
        assert_eq!(after_hover[&abs].display, Display::Block);
        assert!(before_hover[&abs].original_display_inline);
        assert!(!after_hover[&abs].original_display_inline);
        assert!(
            !is_paint_only_change(&before_hover[&abs], &after_hover[&abs]),
            "pre-blockification display change on abspos element must trigger relayout"
        );
    }

    #[test]
    fn paint_only_classification_separates_paint_from_layout_properties() {
        let doc = parse_html(
            "<body><div id='parent'><span id='inherited'>i</span><span id='childw'>w</span></div>\
             <div id='color'>c</div><div id='bg'>b</div><div id='shadow'>s</div>\
             <div id='opacity'>o</div><div id='vars'>v</div><div id='gradient'>g</div>\
             <div id='width'>w</div><div id='height'>h</div><div id='font'>f</div>\
             <div id='display'>d</div><div id='margin'>m</div><div id='padding'>p</div>\
             <div id='border'>b</div><div id='weight'>t</div></body>",
        );
        let sheet = parse_stylesheet(
            r#"
            div, span { color: rgb(10, 10, 10); }
            #parent { --ink: rgb(10, 10, 10); --w: 10px; }
            #parent:hover { --ink: rgb(200, 10, 10); --w: 30px; }
            #inherited { color: inherit; }
            #childw { width: var(--w); }
            #color:hover { color: rgb(200, 10, 10); }
            #bg { background-color: rgb(10, 10, 10); }
            #bg:hover { background-color: rgb(200, 10, 10); }
            #shadow { box-shadow: 0 1px 2px black; }
            #shadow:hover { box-shadow: 0 2px 4px black; }
            #opacity { opacity: 0.5; }
            #opacity:hover { opacity: 0.8; }
            #vars { --ink: rgb(10, 10, 10); color: var(--ink); }
            #vars:hover { --ink: rgb(200, 10, 10); }
            #gradient { background-image: linear-gradient(red, blue); }
            #gradient:hover { background-image: linear-gradient(blue, red); }
            #width { width: 10px; } #width:hover { width: 20px; }
            #height { height: 10px; } #height:hover { height: 20px; }
            #font { font-size: 12px; } #font:hover { font-size: 14px; }
            #display { display: block; } #display:hover { display: inline-block; }
            #margin { margin-left: 1px; } #margin:hover { margin-left: 3px; }
            #padding { padding-left: 1px; } #padding:hover { padding-left: 3px; }
            #border { border-left: 1px solid black; } #border:hover { border-left: 2px solid black; }
            #weight { font-weight: 400; } #weight:hover { font-weight: 700; }
            "#,
        );
        let vp = MediaViewport {
            width: 600.0,
            height: 400.0,
            dark_mode: false,
            reduced_motion: false,
        };
        let base = compute_styles(
            &doc,
            std::slice::from_ref(&sheet),
            vp,
            &InteractionState::default(),
        );
        for id in ["color", "bg", "shadow", "opacity", "vars", "gradient"] {
            let node = doc.get_element_by_id(id).unwrap();
            let mut state = InteractionState::default();
            state.hovered.insert(node);
            let after = compute_styles(&doc, std::slice::from_ref(&sheet), vp, &state);
            assert!(
                is_paint_only_change(&base[&node], &after[&node]),
                "{id} change must stay paint-only"
            );
        }
        // A parent custom-property flip: inherited color stays paint-only,
        // while a descendant whose width resolves var(--w) must relayout.
        let parent = doc.get_element_by_id("parent").unwrap();
        let inherited = doc.get_element_by_id("inherited").unwrap();
        let childw = doc.get_element_by_id("childw").unwrap();
        let mut hovered_parent = InteractionState::default();
        hovered_parent.hovered.insert(parent);
        let after_parent =
            compute_styles(&doc, std::slice::from_ref(&sheet), vp, &hovered_parent);
        assert!(is_paint_only_change(
            &base[&inherited],
            &after_parent[&inherited]
        ));
        assert!(!is_paint_only_change(
            &base[&childw],
            &after_parent[&childw]
        ));
        for id in [
            "width", "height", "font", "display", "margin", "padding", "border", "weight",
        ] {
            let node = doc.get_element_by_id(id).unwrap();
            let mut state = InteractionState::default();
            state.hovered.insert(node);
            let after = compute_styles(&doc, std::slice::from_ref(&sheet), vp, &state);
            assert!(
                !is_paint_only_change(&base[&node], &after[&node]),
                "{id} change must trigger layout"
            );
        }
    }

    #[test]
    fn floated_first_letter_exposes_float_exclusion_outside_line_metrics() {
        let (doc, tree) = layout_for(
            r#"<p id="p">Hello world wrapping beside drop cap and then continuing underneath on later lines once past float height</p>
               <p id="bfc">A</p>
               <p id="rf">Right float first letter text wraps beside right drop cap cleanly</p>"#,
            "body{margin:0;font:16px/20px monospace}
             #p{width:220px;margin:0}
             #p::first-letter{float:left;font-size:60px;line-height:60px;margin-right:8px}
             #bfc{display:flow-root;width:220px;margin:0}
             #bfc::first-letter{float:left;font-size:60px;line-height:60px}
             #rf{width:220px;margin:0}
             #rf::first-letter{float:right;font-size:60px;line-height:60px;margin-left:8px}",
            400.0,
            400.0,
        );
        fn find_node<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a LayoutNode> {
            if node.dom_node == Some(id) {
                return Some(node);
            }
            node.children.iter().find_map(|c| find_node(c, id))
        }

        let p_id = doc.get_element_by_id("p").unwrap();
        let p_node = find_node(&tree.root, p_id).expect("p layout node");
        let drop_cap = p_node
            .children
            .iter()
            .find(|c| c.style.float == FloatMode::Left)
            .expect("floated ::first-letter box");
        let cap_mb = drop_cap.dims.margin_box();
        assert!(cap_mb.height >= 59.0, "drop cap height should be ~60px, got {}", cap_mb.height);
        assert_eq!(drop_cap.text_runs.len(), 1);
        assert_eq!(drop_cap.text_runs[0].text, "H");

        // Remaining text starts with "ello" on line 0 beside the float at normal 20px line height.
        let first_run = p_node.text_runs.first().expect("first inline text run");
        assert_eq!(first_run.text, "ello");
        assert!(
            first_run.rect.x >= cap_mb.right() - 0.5,
            "line 0 should start after drop cap right edge ({}), got {}",
            cap_mb.right(),
            first_run.rect.x
        );
        assert!(
            first_run.rect.height <= 20.5,
            "line 0 must keep normal 20px height instead of 60px drop cap height, got {}",
            first_run.rect.height
        );

        // Second line must start at ~20px (beside the 60px drop cap), NOT below 60px!
        let line1_run = p_node
            .text_runs
            .iter()
            .find(|r| r.rect.y > first_run.rect.y + 10.0)
            .expect("second wrapped line");
        assert!(
            line1_run.rect.y < cap_mb.bottom() - 10.0,
            "line 1 (y={}) must sit beside drop cap (bottom={})",
            line1_run.rect.y,
            cap_mb.bottom()
        );
        assert!(
            line1_run.rect.x >= cap_mb.right() - 0.5,
            "line 1 (x={}) must wrap beside drop cap (right={})",
            line1_run.rect.x,
            cap_mb.right()
        );

        // Once below the 60px drop cap, lines return to the left edge `p_node.dims.content.x`.
        let below_run = p_node
            .text_runs
            .iter()
            .find(|r| r.rect.y >= cap_mb.bottom() - 0.5)
            .expect("line below drop cap");
        assert!(
            (below_run.rect.x - p_node.dims.content.x).abs() < 0.5,
            "lines below drop cap should return to left edge {}, got {}",
            p_node.dims.content.x,
            below_run.rect.x
        );

        // Single-letter BFC (`display: flow-root`) must enclose its floated `::first-letter`.
        let bfc_id = doc.get_element_by_id("bfc").unwrap();
        assert!(
            tree.node_bounds[&bfc_id].height >= 59.0,
            "BFC must enclose single-letter floated ::first-letter, got {}",
            tree.node_bounds[&bfc_id].height
        );

        // `float: right` ::first-letter creates a right float box aligned to the right edge.
        let rf_id = doc.get_element_by_id("rf").unwrap();
        let rf_node = find_node(&tree.root, rf_id).expect("rf layout node");
        let rcap = rf_node
            .children
            .iter()
            .find(|c| c.style.float == FloatMode::Right)
            .expect("right-floated ::first-letter box");
        let rmb = rcap.dims.margin_box();
        assert!(
            (rmb.right() - rf_node.dims.content.right()).abs() < 1.0,
            "right drop cap right edge ({}) should align with container right ({})",
            rmb.right(),
            rf_node.dims.content.right()
        );
        assert!(
            rf_node
                .text_runs
                .iter()
                .filter(|r| r.rect.y < rmb.bottom() - 0.5)
                .all(|r| r.rect.right() <= rmb.x + 1.0),
            "lines beside right drop cap must stay left of {}",
            rmb.x
        );
    }

    #[test]
    fn flow_root_bfc_prevents_margin_collapse_contains_and_avoids_floats() {
        let (doc, tree) = layout_for(
            r#"<div id="wrap"><span id="fr"><div id="inner">x</div></span></div>
               <div id="fwrap"><span id="ffr"><div class="fl"></div></span></div>
               <div id="avoid"><div class="fl"></div><div id="side">y</div></div>"#,
            "body{margin:0;font:16px/1 monospace}
             #wrap,#fwrap{border:1px solid black}
             #fr{display:flow-root;margin:20px 0}
             #inner{margin:20px 0}
             #ffr{display:flow-root}
             .fl{float:left;width:20px;height:40px}
             #side{display:flow-root}",
            400.0,
            300.0,
        );
        let r = |id| tree.node_bounds[&doc.get_element_by_id(id).unwrap()];
        // Margin of #fr (20px) + margin of #inner (20px) do NOT collapse: 20 + 16 + 20 = 56px.
        assert_eq!(r("fr").height, 56.0);
        assert_eq!(r("wrap").height, 98.0);
        // #ffr contains its 40px child float.
        assert_eq!(r("ffr").height, 40.0);
        // #side avoids the preceding 20px left float.
        assert_eq!(r("side").x, 20.0);

        // Percentage-sized BFC beside a float resolves width/padding/margins against the
        // original containing block width (200px), not the reduced float slot (100px).
        let (doc2, tree2) = layout_for(
            r#"<div id="cb"><div id="lfl"></div><div id="pct"></div></div>
               <div id="cb2"><div id="lfl2"></div><div id="pad"></div></div>"#,
            "body{margin:0}
             #cb,#cb2{width:200px;display:flow-root}
             #lfl,#lfl2{float:left;width:100px;height:40px}
             #pct{display:flex;width:50%;height:20px}
             #pad{display:flow-root;width:30%;padding-left:10%;margin-left:10%;height:20px}",
            400.0,
            300.0,
        );
        let r2 = |id| tree2.node_bounds[&doc2.get_element_by_id(id).unwrap()];
        assert_eq!(r2("pct").x, 100.0);
        assert_eq!(r2("pct").y, 0.0);
        assert_eq!(r2("pct").width, 100.0, "50% of 200px CB must stay 100px beside 100px float");
        // #pad: width 30% (60) + padding-left 10% (20) + margin-left 10% (20) = 100px outer, fits beside float!
        assert_eq!(r2("pad").y, r2("cb2").y);
        assert_eq!(r2("pad").x, 120.0, "100px float + 10% of 200px margin-left = 120px");
        assert_eq!(r2("pad").width, 80.0, "30% content (60) + 10% padding-left (20) = 80px border-box");
    }

    #[test]
    fn auto_width_block_after_float_stays_full_width_and_only_lines_wrap() {
        let (doc, tree) = layout_for(
            r#"<div id="box"><div id="fl"></div><section id="s1"><p id="p1">word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word</p></section><div id="fr"></div></div>"#,
            "body{margin:0;font:16px/20px monospace}
             #box{width:780px}
             #fl{float:right;width:331px;height:400px}
             #s1{margin:0}
             #p1{margin:0}
             #fr{display:flow-root;height:10px}",
            900.0,
            600.0,
        );
        let r = |id| tree.node_bounds[&doc.get_element_by_id(id).unwrap()];
        // CSS 2.1 §9.5: an ordinary auto-width block keeps the full containing
        // block width even when it starts beside a float.
        assert_eq!(r("s1").x, 0.0);
        assert_eq!(r("s1").width, 780.0);
        assert_eq!(r("p1").x, 0.0);
        assert_eq!(r("p1").width, 780.0);

        // Only line boxes are narrowed by the float.
        fn find_node<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a LayoutNode> {
            if node.dom_node == Some(id) {
                return Some(node);
            }
            node.children.iter().find_map(|c| find_node(c, id))
        }
        let p_id = doc.get_element_by_id("p1").unwrap();
        let p_node = find_node(&tree.root, p_id).expect("p1 layout node");
        let first_line_bottom = p_node.text_runs.first().expect("first run").rect.bottom();
        let first_line_runs: Vec<_> = p_node
            .text_runs
            .iter()
            .filter(|run| run.rect.y < first_line_bottom)
            .collect();
        assert!(!first_line_runs.is_empty());
        assert!(
            first_line_runs.iter().all(|run| run.rect.right() <= 449.0 + 0.5),
            "line boxes beside the 331px right float must end by x=449"
        );
        assert!(
            p_node.text_runs.iter().any(|run| run.rect.y > first_line_bottom),
            "text must wrap onto a second line beside the float"
        );
        // An explicit BFC root still narrows to the float slot.
        assert_eq!(r("fr").x, 0.0);
        assert_eq!(r("fr").width, 449.0);
    }

    #[test]
    fn empty_self_collapsing_block_collapses_margins_in_flow_grid_and_negative() {
        let (doc, tree) = layout_for(
            r#"<div id="flow"><div id="a">A</div><div id="empty"></div><div id="b">B</div></div>
               <div id="grid"><div id="wrap"><div id="notice"></div></div><div id="cell">C</div></div>
               <div id="neg"><div id="n1"></div><div id="nempty"></div><div id="n2"></div></div>
               <div id="collapse"><div id="c1"></div><div id="c2"></div></div>"#,
            "body{margin:0;font:16px/20px monospace}
             #flow{width:300px;border:1px solid black}
             #a,#b{margin:0;height:10px}
             #empty{margin:24px 0;height:0}
             #grid{width:300px;display:grid;grid-template-columns:150px 150px;grid-template-rows:min-content 1fr}
             #wrap{grid-column:1/3}
             #notice{margin:24px 0;height:0}
             #cell{margin:0}
             #neg{width:300px;border:1px solid black}
             #n1,#n2{margin:0;height:10px}
             #nempty{margin:-10px 0 -6px}
             #collapse{width:200px;border:1px solid black}
             #c1{height:10px;margin:0 0 20px}
             #c2{height:10px;margin:30px 0 0}",
            600.0,
            600.0,
        );
        let r = |id| tree.node_bounds[&doc.get_element_by_id(id).unwrap()];

        // Ordinary flow: empty block top and bottom 24px margins collapse through it.
        assert_eq!(r("empty").height, 0.0);
        assert_eq!(r("empty").y, r("a").y + 10.0 + 24.0);
        assert_eq!(r("b").y, r("a").y + 10.0 + 24.0);
        assert_eq!(r("flow").height, 1.0 + 10.0 + 24.0 + 10.0 + 1.0);

        // Grid row item (.notice-wrap establishes a BFC): collapsed 24px margin, not 48px.
        assert_eq!(r("wrap").height, 24.0);
        assert_eq!(r("notice").y, r("wrap").y + 24.0);
        assert_eq!(r("cell").y, r("wrap").y + 24.0);

        // Negative adjoining margins collapse to the most negative one (-10).
        assert_eq!(r("n2").y, r("n1").y + 10.0 - 10.0);
        assert_eq!(r("neg").height, 1.0 + 10.0 + 1.0);

        // Regular sibling margin collapsing still takes the maximum positive margin.
        assert_eq!(r("c2").y, r("c1").y + 10.0 + 30.0);
        assert_eq!(r("collapse").height, 1.0 + 10.0 + 30.0 + 10.0 + 1.0);
    }

    #[test]
    fn inline_breaks_only_at_break_opportunities_and_after_atomic_boxes() {
        let (doc, tree) = layout_for(
            r#"<div id="a">aaaa <span id="a1">bbbb</span><sup id="as">xx</sup>.<span id="a2">cc</span></div>
               <div id="b">aaaa <span id="b1">bbbb</span><span id="b2">xxxx</span>.</div>
               <div id="c"><span id="c1" style="display:inline-block">AAAA</span><span id="c2" style="display:inline-block">BBBB</span></div>
               <div id="d"><span id="d1" style="display:inline-block">BBBB</span><span id="d2">cccc</span></div>
               <div id="e">aaaa<span id="e1" style="display:inline-block">BBBB</span></div>"#,
            "body{margin:0;font:16px/20px monospace}
             #a,#b{width:70px}
             #c,#d,#e{width:60px}",
            400., 600.,
        );
        let r = |id| tree.node_bounds[&doc.get_element_by_id(id).unwrap()];
        // No break opportunity between an inline element and following text:
        // "bbbb<sup>xx</sup>.cc" is one unbreakable group, wrapped at the
        // preceding space even though the group is wider than the line.
        assert!(r("a1").y > r("a").y + 19.0, "a1={:?} a={:?}", r("a1"), r("a"));
        assert_eq!(r("a2").y, r("a1").y);
        assert!((r("as").y - r("a1").y).abs() < 10.0);
        assert!(r("a2").x >= r("as").x + r("as").width - 0.5);
        // Adjacent inline spans without whitespace stay on the same line.
        assert_eq!(r("b2").y, r("b1").y);
        assert!(r("b2").x >= r("b1").x + r("b1").width - 0.5);
        // Atomic inline boxes provide break opportunities before and after.
        assert!(r("c2").y >= r("c1").y + 19.5, "c1={:?} c2={:?}", r("c1"), r("c2"));
        assert!(r("d2").y >= r("d1").y + 19.5, "d1={:?} d2={:?}", r("d1"), r("d2"));
        assert!(r("e1").y > r("e").y + 19.0, "e={:?} e1={:?}", r("e"), r("e1"));
    }

    #[test]
    fn vertical_align_shifts_text_through_nested_inline_ancestors() {
        let (doc, tree) = layout_for(
            r#"<p id="p"><span id="n" class="ref">x</span><sup id="sup" class="ref"><a id="a">[1]</a></sup><span id="sw" class="ref" style="vertical-align:sub"><a id="sb">y</a></span></p>
               <div id="q"><span id="bq">z</span><span id="sq" style="vertical-align:super">z</span></div>"#,
            "body{margin:0;font:16px/26px Arial}
             p{margin:0}
             .ref{font-size:85%;line-height:1}
             #q{margin:0;font-size:32px;line-height:40px}",
            600., 300.,
        );
        fn find_node<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a LayoutNode> {
            if node.dom_node == Some(id) {
                return Some(node);
            }
            node.children.iter().find_map(|c| find_node(c, id))
        }
        let p_node = find_node(&tree.root, doc.get_element_by_id("p").unwrap()).unwrap();
        let run_y = |text: &str| {
            p_node
                .text_runs
                .iter()
                .find(|r| r.text == text)
                .unwrap_or_else(|| panic!("run {text}"))
                .rect
                .y
        };
        let x_y = run_y("x");
        let one_y = run_y("[1]");
        let y_y = run_y("y");
        // Chrome 159 raises `sup` content by parent-font-size/3 + 1px
        // (6.33px at 16px) through nested inline boxes such as `sup > a`.
        let raised = x_y - one_y;
        assert!((raised - (16.0 / 3.0 + 1.0)).abs() < 0.6, "raised={raised}");
        // The reported rect of sup/a must match the painted text run.
        let r = |id: &str| tree.node_bounds[&doc.get_element_by_id(id).unwrap()];
        assert!((r("sup").y - one_y).abs() < 1.0, "sup rect {:?} run_y {one_y}", r("sup"));
        assert!((r("a").y - one_y).abs() < 1.0, "a rect {:?} run_y {one_y}", r("a"));
        // `sub` lowers by parent-font-size/5 + 1px (4.2px at 16px).
        let lowered = y_y - x_y;
        assert!((lowered - (16.0 / 5.0 + 1.0)).abs() < 0.6, "lowered={lowered}");
        // Nested parent inline font-size (32px) drives the super shift.
        let q_node = find_node(&tree.root, doc.get_element_by_id("q").unwrap()).unwrap();
        let z_runs: Vec<f32> = q_node.text_runs.iter().map(|r| r.rect.y).collect();
        assert_eq!(z_runs.len(), 2);
        let raised_q = z_runs[0] - z_runs[1];
        assert!((raised_q - (32.0 / 3.0 + 1.0)).abs() < 0.6, "raised_q={raised_q}");
    }

    #[test]
    fn first_child_top_margin_collapses_through_non_bfc_ancestors() {
        let (doc, tree) = layout_for(
            r#"<h1 id="h">H</h1><div id="box"><section id="s0"><table id="fl"></table><p id="p0">A</p><p id="p0b">C</p></section><section id="s1"><div id="head"><h2 id="h2">T</h2></div><p id="p1">D</p></section></div>"#,
            "body{margin:0;padding:12px;font:16px/20px monospace}
             h1{font-size:16px;line-height:18px;margin:10px 0 4px}
             #box{width:780px;position:relative}
             #fl{float:right;width:331px;height:100px;margin:0 0 7px 14px}
             #s0,#s1{margin:0}
             p{margin:8px 0 16px;height:20px}
             #head{display:flow-root;height:31px;margin:6px 0}
             #h2{margin:0;font-size:24px;line-height:27px}",
            900., 600.,
        );
        let r = |id| tree.node_bounds[&doc.get_element_by_id(id).unwrap()];
        // h1 bottom = 22 + 18 = 40. #p0's 8px top margin collapses through
        // #s0 and #box and adjoins h1's 4px bottom margin: all start at 48.
        assert_eq!(r("h").y, 22.0);
        assert_eq!(r("box").y, 48.0);
        assert_eq!(r("s0").y, 48.0);
        assert_eq!(r("p0").y, 48.0);
        assert_eq!(r("p0b").y, 48.0 + 20.0 + 16.0);
        // #s0's auto height excludes the collapsed top/bottom margins.
        assert_eq!(r("s0").height, 20.0 + 16.0 + 20.0);
        // #p0b's 16px bottom margin stays the gap to #s1; the flow-root
        // heading's 6px top margin collapses with #s1 (not through it).
        assert_eq!(r("s1").y, 120.0);
        assert_eq!(r("head").y, 120.0);
        assert_eq!(r("p1").y, 120.0 + 31.0 + 8.0);
        assert_eq!(r("s1").height, 31.0 + 8.0 + 20.0);
    }

    #[test]
    fn first_child_collapsing_parent_box_matches_child_border_box() {
        let (doc, tree) = layout_for(
            r#"<div id="outer"><div id="inner"></div></div>"#,
            "body{margin:8px;font:16px/20px monospace}
             #outer{margin-top:20px}
             #inner{margin-top:10px;height:10px}",
            400., 300.,
        );
        let r = |id| tree.node_bounds[&doc.get_element_by_id(id).unwrap()];
        // #inner's 10px margin collapses with #outer's 20px margin; #outer's
        // border box coincides with #inner's and excludes the inner margin.
        assert_eq!(r("outer").y, 20.0);
        assert_eq!(r("inner").y, 20.0);
        assert_eq!(r("outer").height, 10.0);
        let body_id = doc.body().unwrap();
        assert_eq!(tree.node_bounds[&body_id].y, 20.0);
    }

    #[test]
    fn min_height_border_box_absorbs_trailing_margin_like_chrome() {
        // Chrome 159 reference: border-box min-height 20 with padding-top 20
        // leaves a 0px content minimum, so p1 collapses the child's 30px
        // bottom margin outward: p1 stays 30px tall and the next sibling
        // starts at y=60. content-box min-height 20 binds at 20px content,
        // so p2 absorbs the trailing margin inside its 40px border box and
        // the next sibling starts at y=110.
        let (doc, tree) = layout_for(
            r#"<div id="p1"><div id="ch1"></div></div><div id="a1"></div>
               <div id="p2"><div id="ch2"></div></div><div id="a2"></div>"#,
            "html,body{margin:0}
             #p1{box-sizing:border-box;min-height:20px;padding-top:20px;margin:0}
             #p2{box-sizing:content-box;min-height:20px;padding-top:20px;margin:0}
             #ch1,#ch2{height:10px;margin-bottom:30px}
             #a1,#a2{height:10px}",
            400., 400.,
        );
        let r = |id| tree.node_bounds[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(r("p1").height, 30.0);
        assert_eq!(r("ch1").y, 20.0);
        assert_eq!(r("a1").y, 60.0);
        assert_eq!(r("p2").y, 70.0);
        assert_eq!(r("p2").height, 40.0);
        assert_eq!(r("a2").y, 110.0);
    }

    #[test]
    fn nested_inline_elements_record_bounds() {
        let (doc, tree) = layout_for(
            r#"<p id="p">text <sup id="sup"><a id="aref" href="n"><span id="sptext">[1]</span></a></sup> tail</p>"#,
            "body{margin:0;font:16px/20px monospace}
             #p{margin:0}
             #sup{display:inline;font-size:85%;line-height:1;vertical-align:baseline;white-space:nowrap}
             #aref{display:inline}
             #sptext{display:inline}",
            400.0,
            200.0,
        );
        let r = |id| tree.node_bounds[&doc.get_element_by_id(id).unwrap()];
        let sup = r("sup");
        let aref = r("aref");
        let sptext = r("sptext");
        assert!(sup.width > 0.0 && sup.height > 0.0, "sup rect must be non-empty: {sup:?}");
        assert!(aref.width > 0.0 && aref.height > 0.0, "a rect must be non-empty: {aref:?}");
        assert!(sptext.width > 0.0 && sptext.height > 0.0, "span rect must be non-empty: {sptext:?}");
        assert!(aref.x >= sup.x - 0.01 && aref.right() <= sup.right() + 0.01);
        assert!(aref.y >= sup.y - 0.01 && aref.bottom() <= sup.bottom() + 0.01);

        fn find_node<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a LayoutNode> {
            if node.dom_node == Some(id) {
                return Some(node);
            }
            node.children.iter().find_map(|c| find_node(c, id))
        }
        let p_node = find_node(&tree.root, doc.get_element_by_id("p").unwrap()).expect("p node");
        let run = p_node
            .text_runs
            .iter()
            .find(|r| r.text == "[1]")
            .expect("text run [1]");
        assert!(run.rect.x >= sup.x - 0.5 && run.rect.right() <= sup.right() + 0.5);
        assert!(
            run.rect.x >= sup.x - 0.5
                && run.rect.right() <= sup.right() + 0.5
                && run.rect.y >= sup.y - 1.5
                && run.rect.bottom() <= sup.bottom() + 1.5,
            "the [1] text run must lie inside the sup rect: sup={sup:?} run={:?}",
            run.rect
        );
    }

    #[test]
    fn display_contents_preserves_text_style_pseudos_tables_and_suppresses_oof() {
        let (doc, tree) = layout_for(
            r#"<div id="host"><span id="c">hello</span></div>
               <div id="oof" style="display:contents;position:absolute;right:0"><span id="oof_child">ok</span></div>
               <div id="tbl"><div style="display:contents"><div id="c1" style="display:table-cell;width:40px;height:20px">a</div><div id="c2" style="display:table-cell;width:40px;height:20px">b</div></div></div>"#,
            "body{margin:0}
             #host{color:rgb(255,0,0)}
             #c{display:contents;color:rgb(0,128,0)}
             #c::before{content:'pre'}
             #c::after{content:'post'}",
            400.0,
            300.0,
        );
        // `#oof` itself generates no box (`node_bounds` has no entry), while its child lays out in normal flow.
        assert!(!tree.node_bounds.contains_key(&doc.get_element_by_id("oof").unwrap()));
        assert!(tree.node_bounds.contains_key(&doc.get_element_by_id("c1").unwrap()));
        let c1 = tree.node_bounds[&doc.get_element_by_id("c1").unwrap()];
        let c2 = tree.node_bounds[&doc.get_element_by_id("c2").unwrap()];
        assert_eq!(c1.y, c2.y, "cells unwrapped from display:contents must share an anonymous table row");
        assert!(c2.x >= c1.x + c1.width - 0.5);

        fn collect_runs<'a>(node: &'a LayoutNode, out: &mut Vec<&'a TextRun>) {
            out.extend(node.text_runs.iter());
            for ch in &node.children {
                collect_runs(ch, out);
            }
        }
        let mut runs = Vec::new();
        collect_runs(&tree.root, &mut runs);
        assert!(runs.iter().any(|r| r.text == "pre"), "expected ::before of display:contents");
        assert!(runs.iter().any(|r| r.text == "post"), "expected ::after of display:contents");
        let hello = runs.iter().find(|r| r.text == "hello").expect("hello run");
        assert_eq!(hello.style.color, ferrum_css::CssColor::rgb(0, 128, 0));
    }

    #[test]
    fn first_line_preserves_explicit_descendant_styles_even_when_equal_to_parent() {
        let (_doc, tree) = layout_for(
            r#"<p id="p"><span style="color:rgb(0,0,0);font-size:16px;font-weight:400"><em>explicit</em></span> <span style="display:contents;color:rgb(0,0,0)">contents_explicit</span> <span style="color:inherit">inherited</span></p>"#,
            "body{margin:0}
             #p{color:rgb(0,0,0);font-size:16px;font-weight:400}
             #p::first-line{color:rgb(255,0,0);font-size:32px;font-weight:700}",
            600.0,
            200.0,
        );
        fn collect_runs<'a>(node: &'a LayoutNode, out: &mut Vec<&'a TextRun>) {
            out.extend(node.text_runs.iter());
            for ch in &node.children {
                collect_runs(ch, out);
            }
        }
        let mut runs = Vec::new();
        collect_runs(&tree.root, &mut runs);
        let explicit = runs.iter().find(|r| r.text == "explicit").expect("explicit run");
        assert_eq!(explicit.style.color, ferrum_css::CssColor::rgb(0, 0, 0));
        assert_eq!(explicit.style.font_size, 16.0);
        assert_eq!(explicit.style.font_weight, 400);

        let contents_exp = runs
            .iter()
            .find(|r| r.text == "contents_explicit")
            .expect("contents_explicit run");
        assert_eq!(contents_exp.style.color, ferrum_css::CssColor::rgb(0, 0, 0));
        assert_eq!(contents_exp.style.font_size, 32.0);

        let inherited = runs.iter().find(|r| r.text == "inherited").expect("inherited run");
        assert_eq!(inherited.style.color, ferrum_css::CssColor::rgb(255, 0, 0));
        assert_eq!(inherited.style.font_size, 32.0);
        assert_eq!(inherited.style.font_weight, 700);
    }

    #[test]
    fn flattened_inline_wrapper_preserves_pseudos_and_first_line_restores_original_case() {
        let (_doc, tree) = layout_for(
            r#"<div id="wrap"><span id="outer"><span><div>body</div></span></span></div>
               <p id="p1">mixed Case wraps onto secondLine</p>
               <p id="p2">mixed</p>
               <p id="p3">mixed</p>"#,
            "body{margin:0;font:16px/20px monospace}
             #outer::before{content:'prefix'}
             #outer::after{content:'suffix'}
             #p1{width:110px;text-transform:uppercase}
             #p1::first-line{text-transform:none}
             #p2{text-transform:uppercase}
             #p2::first-letter{text-transform:none}
             #p3{text-transform:uppercase}
             #p3::first-letter{float:left;text-transform:none}",
            400.0,
            400.0,
        );
        fn collect_runs<'a>(node: &'a LayoutNode, out: &mut Vec<&'a TextRun>) {
            out.extend(node.text_runs.iter());
            for ch in &node.children {
                collect_runs(ch, out);
            }
        }
        let mut runs = Vec::new();
        collect_runs(&tree.root, &mut runs);
        let texts: Vec<&str> = runs.iter().map(|r| r.text.as_str()).collect();
        // Flattened nested inline wrapper preserves both ::before and ::after around <div>body</div>.
        assert!(texts.contains(&"prefix"), "expected #outer::before 'prefix', got {texts:?}");
        assert!(texts.contains(&"body"), "expected inner 'body', got {texts:?}");
        assert!(texts.contains(&"suffix"), "expected #outer::after 'suffix', got {texts:?}");

        // #p1: first line has `text-transform: none` -> original casing "mixed" & "Case";
        // wrapped words on subsequent lines retain parent `text-transform: uppercase` -> "SECONDLINE".
        assert!(texts.contains(&"mixed"), "expected original 'mixed' on ::first-line, got {texts:?}");
        assert!(texts.contains(&"Case"), "expected original 'Case' on ::first-line, got {texts:?}");
        assert!(texts.contains(&"SECONDLINE"), "expected wrapped 'SECONDLINE', got {texts:?}");

        // #p2 (inline ::first-letter) and #p3 (floated ::first-letter): original lowercase 'm' + uppercase 'IXED'.
        assert_eq!(
            texts.iter().filter(|&&t| t == "m").count(),
            2,
            "expected lowercase 'm' from both inline and floated ::first-letter, got {texts:?}"
        );
        assert_eq!(
            texts.iter().filter(|&&t| t == "IXED").count(),
            2,
            "expected uppercase 'IXED' tails for #p2 and #p3, got {texts:?}"
        );
    }

    #[test]
    fn balanced_words_keep_spaces_line_count_and_box_width() {
        fn find(node: &LayoutNode, id: NodeId) -> Option<&LayoutNode> {
            if node.dom_node == Some(id) {
                return Some(node);
            }
            node.children.iter().find_map(|c| find(c, id))
        }
        // Use the actual font metrics to leave room for four words, with
        // their three separators, regardless of the platform font fallback.
        let html = "<div id=a>abc abc abc abc abc abc</div><div id=b>abc abc abc abc abc abc</div>";
        let css = "body{margin:0;font:16px/20px monospace}";
        let (measure_doc, measure) = layout_for(html, css, 900., 400.);
        let runs = &find(&measure.root, measure_doc.get_element_by_id("a").unwrap()).unwrap().text_runs;
        let width = (runs[3].rect.right() - runs[0].rect.x).ceil() + 1.;
        let (doc, tree) = layout_for(html,
            &format!("{css} div{{width:{width}px}} #b{{text-wrap:balance}}"), 900., 400.);
        let node = |id| find(&tree.root, doc.get_element_by_id(id).unwrap()).unwrap();
        let rows = |n: &LayoutNode| n.text_runs.chunk_by(|a, b| a.rect.y == b.rect.y)
            .map(<[_]>::len).collect::<Vec<_>>();
        assert_eq!(rows(node("a")), [4, 2]);
        assert_eq!(rows(node("b")), [3, 3]);
        assert_eq!(node("b").dims.content.width, width);
        assert_eq!(node("a").dims.content.height, node("b").dims.content.height);
        let balanced = &node("b").text_runs;
        assert!(balanced[1].rect.x > balanced[0].rect.right());
        assert_eq!(balanced[0].rect.x, balanced[3].rect.x);
    }

    #[test]
    fn balanced_inline_rows_preserve_line_count_and_alignment() {
        let cells = |name: &str| (1..=6)
            .map(|i| format!(r#"<i id="{name}{i}"></i>"#))
            .collect::<String>();
        let html = format!(
            r#"<main><div id="a">{}</div><div id="b">{}</div><div id="c">{}</div></main>"#,
            cells("a"), cells("b"), cells("c")
        );
        let (doc, tree) = layout_for(
            &html,
            "body{margin:0}main{text-wrap:balance}div{width:168px;text-align:center}
             i{display:inline-block;width:40px;height:15px}
             #a{text-wrap:wrap}#c{text-wrap-mode:nowrap}",
            400.0, 400.0,
        );
        let rect = |id| tree.node_bounds[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(rect("a1").y, rect("a4").y);
        assert!(rect("a5").y > rect("a4").y);
        assert_eq!(rect("b1").y, rect("b3").y);
        assert!(rect("b4").y > rect("b3").y);
        assert_eq!(rect("b4").y, rect("b6").y);
        assert_eq!(rect("a").height, rect("b").height);
        assert_eq!(rect("b1").x - rect("b").x, 24.);
        assert_eq!(rect("b4").x, rect("b1").x);
        assert_eq!(rect("c6").y, rect("c1").y);
    }

    #[test]
    fn nowrap_preserved_across_atomic_inline_and_honors_descendant_override() {
        let (doc, tree) = layout_for(
            r#"<div id="a"><span id="ib" style="display:inline-block;width:90px;height:10px;white-space:normal"></span> hello world</div>
               <div id="b">hello <span id="ib2" style="display:inline-block;width:90px;height:10px"></span></div>
               <div id="c"><span style="white-space:normal">hello world</span></div>
               <div id="d"><span style="white-space:nowrap">alpha</span> <span style="white-space:nowrap">beta</span></div>"#,
            "body{margin:0;font:16px/20px monospace}
             #a,#b{width:100px;white-space:nowrap}
             #c{width:70px;white-space:nowrap}
             #d{width:50px;white-space:normal}",
            400.0,
            400.0,
        );
        fn find<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a LayoutNode> {
            if node.dom_node == Some(id) {
                return Some(node);
            }
            node.children.iter().find_map(|c| find(c, id))
        }
        // #a: 90px inline-block + "hello world" in 100px nowrap box stays on a single line.
        let a = find(&tree.root, doc.get_element_by_id("a").unwrap()).unwrap();
        let ib = tree.node_bounds[&doc.get_element_by_id("ib").unwrap()];
        let hello = a.text_runs.iter().find(|r| r.text == "hello").expect("hello");
        let world = a.text_runs.iter().find(|r| r.text == "world").expect("world");
        assert!(
            (hello.rect.y - world.rect.y).abs() < 0.5,
            "expected nowrap words on same line: hello={:?} world={:?}",
            hello.rect,
            world.rect
        );
        assert!(
            hello.rect.x >= ib.right() - 0.5 && (hello.rect.y - ib.y).abs() < 20.0,
            "expected 'hello' to stay on same line after 90px inline-block: ib={ib:?} hello={:?}",
            hello.rect
        );
        assert!(a.dims.content.height <= 22.0, "expected single line height, got {}", a.dims.content.height);

        // #b: text followed by 90px inline-block in 100px nowrap box stays on one line.
        let b = find(&tree.root, doc.get_element_by_id("b").unwrap()).unwrap();
        let ib2 = tree.node_bounds[&doc.get_element_by_id("ib2").unwrap()];
        let b_hello = b.text_runs.iter().find(|r| r.text == "hello").expect("b hello");
        assert!(
            ib2.x >= b_hello.rect.right() - 0.5,
            "expected inline-block to stay on same line after 'hello': hello={:?} ib2={ib2:?}",
            b_hello.rect
        );

        // #c: descendant `white-space: normal` inside `nowrap` parent still wraps.
        let c = find(&tree.root, doc.get_element_by_id("c").unwrap()).unwrap();
        let c_hello = c.text_runs.iter().find(|r| r.text == "hello").expect("c hello");
        let c_world = c.text_runs.iter().find(|r| r.text == "world").expect("c world");
        assert!(
            c_world.rect.y > c_hello.rect.y + 5.0,
            "expected explicit white-space:normal descendant to wrap: hello={:?} world={:?}",
            c_hello.rect,
            c_world.rect
        );

        // #d: normal space between two nowrap spans in a narrow normal container still wraps.
        let d = find(&tree.root, doc.get_element_by_id("d").unwrap()).unwrap();
        let alpha = d.text_runs.iter().find(|r| r.text == "alpha").expect("alpha");
        let beta = d.text_runs.iter().find(|r| r.text == "beta").expect("beta");
        assert!(
            beta.rect.y > alpha.rect.y + 5.0,
            "expected normal space between nowrap spans to wrap: alpha={:?} beta={:?}",
            alpha.rect,
            beta.rect
        );
    }

    #[test]
    fn empty_and_whitespace_display_contents_pseudos_do_not_create_flex_items() {
        let (doc, tree) = layout_for(
            r#"<div id="f1" class="flex"><div class="empty"></div><div id="r1" class="real"></div></div>
               <div id="f2" class="flex"><div class="ws"></div><div id="r2" class="real"></div></div>
               <div id="f3" class="flex"><div class="nonempty"></div><div id="r3" class="real"></div></div>"#,
            "body{margin:0;font:16px/20px monospace}
             .flex{display:flex;gap:20px;width:300px}
             .empty,.ws,.nonempty{display:contents}
             .empty::before{content:'';display:contents}
             .ws::before{content:'   \t\n';display:contents}
             .nonempty::before{content:'Hi';display:contents}
             .real{width:40px;height:20px}",
            400.0,
            200.0,
        );
        let r1 = tree.node_bounds[&doc.get_element_by_id("r1").unwrap()];
        let r2 = tree.node_bounds[&doc.get_element_by_id("r2").unwrap()];
        let r3 = tree.node_bounds[&doc.get_element_by_id("r3").unwrap()];
        assert!(
            r1.x.abs() < 0.5,
            "empty display:contents ::before must not create phantom flex item/gap: r1={r1:?}"
        );
        assert!(
            r2.x.abs() < 0.5,
            "whitespace-only display:contents ::before must not create phantom flex item/gap: r2={r2:?}"
        );
        assert!(
            r3.x >= 25.0,
            "non-empty display:contents ::before must create anonymous flex item + 20px gap: r3={r3:?}"
        );
    }

    #[test]
    fn typographic_pseudos_propagate_into_first_in_flow_block_descendant() {
        let (_doc, tree) = layout_for(
            r#"<div id="outer"><div>hello world</div><div>second</div></div>
               <div id="deep"><div><div>deep line</div></div></div>
               <div id="ovr"><div style="color:blue">override</div></div>
               <div id="flt"><div style="float:left">floated</div><div>inflow</div></div>
               <div id="flx"><div style="display:flex"><div>flexitem</div></div><div>afterflex</div></div>"#,
            "body{margin:0;color:black;font:16px/20px monospace}
             #outer::first-line{color:red}
             #deep::first-line{color:green}
             #deep::first-letter{font-size:40px}
             #ovr::first-line{color:red;font-size:28px}
             #ovr::first-letter{color:green}
             #flt::first-line{color:red}
             #flx::first-line{color:red}",
            400.0,
            400.0,
        );
        fn collect_runs<'a>(node: &'a LayoutNode, out: &mut Vec<&'a TextRun>) {
            out.extend(node.text_runs.iter());
            for ch in &node.children {
                collect_runs(ch, out);
            }
        }
        let mut runs = Vec::new();
        collect_runs(&tree.root, &mut runs);
        let run = |t: &str| {
            runs.iter()
                .find(|r| r.text == t)
                .unwrap_or_else(|| panic!("missing run {t:?}, have {:?}", runs.iter().map(|r| &r.text).collect::<Vec<_>>()))
        };
        let black = ferrum_css::CssColor::rgb(0, 0, 0);
        let red = ferrum_css::CssColor::rgb(255, 0, 0);
        let green = ferrum_css::CssColor::rgb(0, 128, 0);
        let blue = ferrum_css::CssColor::rgb(0, 0, 255);

        // #outer: first block child receives ::first-line; second sibling does not.
        assert_eq!(run("hello").style.color, red);
        assert_eq!(run("world").style.color, red);
        assert_eq!(run("second").style.color, black);

        // #deep: nested block descendants receive both ::first-line and ::first-letter.
        assert_eq!(run("d").style.color, green);
        assert_eq!(run("d").style.font_size, 40.0);
        assert_eq!(run("eep").style.color, green);
        assert_eq!(run("eep").style.font_size, 16.0);
        assert_eq!(run("line").style.color, green);

        // #ovr: child explicit `color: blue` overrides #ovr::first-line color while
        // inheriting #ovr::first-line font-size; #ovr::first-letter sits innermost (green).
        assert_eq!(run("o").style.color, green);
        assert_eq!(run("o").style.font_size, 28.0);
        assert_eq!(run("verride").style.color, blue);
        assert_eq!(run("verride").style.font_size, 28.0);

        // #flt: float is out-of-flow so in-flow child still receives #flt::first-line.
        assert_eq!(run("floated").style.color, black);
        assert_eq!(run("inflow").style.color, red);

        // #flx: flex container is not a block container, so neither flexitem nor afterflex gets ::first-line.
        assert_eq!(run("flexitem").style.color, black);
        assert_eq!(run("afterflex").style.color, black);
    }

    #[test]
    fn first_letter_includes_adjacent_leading_and_trailing_punctuation() {
        let (_doc, tree) = layout_for(
            r#"<p id="p1">“Hello” world</p>
               <p id="p2">“A” test</p>
               <p id="p3">“(Bravo)” next</p>
               <p id="p4">I'm fine</p>
               <p id="p5">... end</p>
               <div id="p6"><div>“Drop” cap</div></div>"#,
            "body{margin:0;color:black;font:16px/20px monospace}
             #p1::first-letter{float:left;font-size:60px}
             #p2::first-letter{color:red}
             #p3::first-letter{color:green}
             #p4::first-letter{color:blue}
             #p5::first-letter{color:red}
             #p6::first-letter{float:left;font-size:50px}",
            400.0,
            600.0,
        );
        fn collect_runs<'a>(node: &'a LayoutNode, out: &mut Vec<&'a TextRun>) {
            out.extend(node.text_runs.iter());
            for ch in &node.children {
                collect_runs(ch, out);
            }
        }
        let mut runs = Vec::new();
        collect_runs(&tree.root, &mut runs);
        let texts: Vec<&str> = runs.iter().map(|r| r.text.as_str()).collect();
        let run = |t: &str| {
            runs.iter()
                .find(|r| r.text == t)
                .unwrap_or_else(|| panic!("missing run {t:?}, have {texts:?}"))
        };
        let black = ferrum_css::CssColor::rgb(0, 0, 0);
        let red = ferrum_css::CssColor::rgb(255, 0, 0);
        let green = ferrum_css::CssColor::rgb(0, 128, 0);
        let blue = ferrum_css::CssColor::rgb(0, 0, 255);

        // #p1: floated drop cap includes opening quote + 'H', leaving "ello”".
        assert_eq!(run("“H").style.font_size, 60.0);
        assert_eq!(run("ello”").style.font_size, 16.0);

        // #p2: single letter wrapped in quotes includes both leading and trailing quotes.
        assert_eq!(run("“A”").style.color, red);
        assert_eq!(run("test").style.color, black);

        // #p3: multiple leading punctuation marks + first letter.
        assert_eq!(run("“(B").style.color, green);
        assert_eq!(run("ravo)”").style.color, black);

        // #p4: trailing apostrophe included with first letter.
        assert_eq!(run("I'").style.color, blue);
        assert_eq!(run("m").style.color, black);

        // #p5: punctuation-only first word does not match ::first-letter.
        assert_eq!(run("...").style.color, black);
        assert_eq!(run("end").style.color, black);

        // #p6: propagated floated ::first-letter into first block child includes opening quote.
        assert_eq!(run("“D").style.font_size, 50.0);
        assert_eq!(run("rop”").style.font_size, 16.0);
    }

    #[test]
    fn first_line_recomputes_inherited_unitless_leading_but_preserves_fixed_leading() {
        let (doc, tree) = layout_for(
            r#"<p id="unitless">hello nextline</p>
               <p id="fixed">alpha beta</p>
               <p id="pct">gamma delta</p>
               <p id="fl_ratio"><span style="font-size:40px">big</span></p>"#,
            "body{margin:0;font-family:monospace}
             #unitless{width:130px;font-size:16px;line-height:2}
             #unitless::first-line{font-size:32px}
             #fixed{width:130px;font-size:16px;line-height:20px}
             #fixed::first-line{font-size:32px}
             #pct{width:130px;font-size:16px;line-height:150%}
             #pct::first-line{font-size:32px}
             #fl_ratio{font-size:16px;line-height:1}
             #fl_ratio::first-line{line-height:2}",
            400.0,
            600.0,
        );
        fn find<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a LayoutNode> {
            if node.dom_node == Some(id) {
                return Some(node);
            }
            node.children.iter().find_map(|c| find(c, id))
        }

        // #unitless: `line-height: 2` inherits as ratio -> 32px * 2 = 64px on line 0; line 1 starts 64px below line 0.
        let unitless = find(&tree.root, doc.get_element_by_id("unitless").unwrap()).unwrap();
        let hello = unitless.text_runs.iter().find(|r| r.text == "hello").expect("hello");
        let next = unitless.text_runs.iter().find(|r| r.text == "nextline").expect("nextline");
        assert_eq!(hello.style.font_size, 32.0);
        assert_eq!(hello.style.line_height, 64.0);
        assert_eq!(next.style.font_size, 16.0);
        assert_eq!(next.style.line_height, 32.0);
        assert!(
            (next.rect.y - hello.rect.y - 64.0).abs() < 1.0,
            "expected line 1 to start 64px below line 0 (unitless line-height: 2 * 32px), got hello={:?} next={:?}",
            hello.rect,
            next.rect
        );

        // #fixed: `line-height: 20px` is fixed length -> stays 20px even with 32px ::first-line font-size.
        let fixed = find(&tree.root, doc.get_element_by_id("fixed").unwrap()).unwrap();
        let alpha = fixed.text_runs.iter().find(|r| r.text == "alpha").expect("alpha");
        let beta = fixed.text_runs.iter().find(|r| r.text == "beta").expect("beta");
        assert_eq!(alpha.style.font_size, 32.0);
        assert_eq!(alpha.style.line_height, 20.0);
        assert!(
            (beta.rect.y - alpha.rect.y - 20.0).abs() < 1.0,
            "expected fixed 20px line-height to stay 20px: alpha={:?} beta={:?}",
            alpha.rect,
            beta.rect
        );

        // #pct: `line-height: 150%` computes to 24px on <p> and inherits as fixed 24px length.
        let pct = find(&tree.root, doc.get_element_by_id("pct").unwrap()).unwrap();
        let gamma = pct.text_runs.iter().find(|r| r.text == "gamma").expect("gamma");
        assert_eq!(gamma.style.font_size, 32.0);
        assert_eq!(gamma.style.line_height, 24.0);

        // #fl_ratio: unitless `::first-line { line-height: 2 }` scales with 40px child span -> 80px.
        let fl_ratio = find(&tree.root, doc.get_element_by_id("fl_ratio").unwrap()).unwrap();
        let big = fl_ratio.text_runs.iter().find(|r| r.text == "big").expect("big");
        assert_eq!(big.style.font_size, 40.0);
        assert_eq!(big.style.line_height, 80.0);
    }

    #[test]
    fn first_letter_maps_boundaries_through_expanding_text_transforms() {
        let (_doc, tree) = layout_for(
            r#"<p id="p1">ßabc</p>
               <p id="p2">ßdef</p>
               <p id="p3">ßghi</p>
               <p id="p4">ﬃjkl</p>
               <p id="p5">ßmno</p>"#,
            "body{margin:0;color:black;font:16px/20px monospace}
             #p1,#p2,#p3,#p4{text-transform:uppercase}
             #p1::first-letter{text-transform:none}
             #p2::first-letter{float:left;text-transform:none}
             #p3::first-letter{color:red}
             #p4::first-letter{text-transform:none}
             #p5{text-transform:capitalize}
             #p5::first-letter{text-transform:none}",
            400.0,
            400.0,
        );
        fn collect_runs<'a>(node: &'a LayoutNode, out: &mut Vec<&'a TextRun>) {
            out.extend(node.text_runs.iter());
            for ch in &node.children {
                collect_runs(ch, out);
            }
        }
        let mut runs = Vec::new();
        collect_runs(&tree.root, &mut runs);
        let texts: Vec<&str> = runs.iter().map(|r| r.text.as_str()).collect();
        let run = |t: &str| {
            runs.iter()
                .find(|r| r.text == t)
                .unwrap_or_else(|| panic!("missing run {t:?}, have {texts:?}"))
        };

        // #p1 (inline) & #p2 (floated): `ß` -> `SS` expansion must NOT leave behind a duplicate `S`.
        assert!(texts.contains(&"ABC"), "expected 'ABC' without duplicated 'S', got {texts:?}");
        assert!(!texts.contains(&"SABC"), "unexpected duplicated 'S' in 'SABC': {texts:?}");
        assert!(texts.contains(&"DEF"), "expected floated tail 'DEF' without duplicated 'S', got {texts:?}");
        assert!(!texts.contains(&"SDEF"), "unexpected duplicated 'S' in floated 'SDEF': {texts:?}");
        assert_eq!(texts.iter().filter(|&&t| t == "ß").count(), 3, "expected 3 'ß' first-letters (#p1,#p2,#p5), got {texts:?}");

        // #p3: without text-transform override, both expanded `SS` belong to ::first-letter (red), tail is `GHI` (black).
        assert_eq!(run("SS").style.color, ferrum_css::CssColor::rgb(255, 0, 0));
        assert_eq!(run("GHI").style.color, ferrum_css::CssColor::rgb(0, 0, 0));

        // #p4: 3-char expansion `ﬃ` -> `FFI` leaves `JKL`, not `FIJKL`.
        assert!(texts.contains(&"ﬃ"), "expected 'ﬃ' first-letter, got {texts:?}");
        assert!(texts.contains(&"JKL"), "expected 'JKL' tail, got {texts:?}");

        // #p5: `text-transform: capitalize` on `ßmno` with `::first-letter { text-transform: none }` -> `ß` + `mno`.
        assert!(texts.contains(&"mno"), "expected lowercase 'mno' tail, got {texts:?}");
    }

    #[test]
    fn paint_only_update_preserves_typographic_pseudo_styles() {
        let doc = parse_html(
            r#"<p id="p"><span id="s">hello</span> world</p>
               <p id="fl">Drop cap</p>
               <div id="other">plain</div>"#,
        );
        let sheet = parse_stylesheet(
            "body{margin:0;color:black;font:16px/20px monospace}
             #p{width:300px}
             #p::first-line{font-size:32px;line-height:40px;color:red}
             #p:hover{background:yellow}
             #s:hover{background:cyan}
             #fl::first-letter{color:green;font-size:28px}
             #fl:hover{background:yellow}
             #other:hover{color:blue}",
        );
        let vp = MediaViewport {
            width: 400.0,
            height: 300.0,
            ..Default::default()
        };
        let p_id = doc.get_element_by_id("p").unwrap();
        let s_id = doc.get_element_by_id("s").unwrap();
        let fl_id = doc.get_element_by_id("fl").unwrap();
        let other_id = doc.get_element_by_id("other").unwrap();

        let base = compute_styles(&doc, &[sheet.clone()], vp, &InteractionState::default());
        let mut fonts = FontSystem::new();
        let mut tree = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &base,
            fonts: &mut fonts,
            images: &HashMap::new(),
            viewport_w: 400.0,
            viewport_h: 300.0,
        });

        // 1. Hovering `#p` (changes only background on a `::first-line` block) must NOT
        //    qualify for `is_paint_only_change`, while an unchanged clone still does.
        let hover_p = compute_styles(
            &doc,
            &[sheet.clone()],
            vp,
            &InteractionState {
                hovered: std::collections::HashSet::from([p_id]),
                ..Default::default()
            },
        );
        assert!(is_paint_only_change(&base[&p_id], &base[&p_id].clone()));
        assert!(!is_paint_only_change(&base[&p_id], &hover_p[&p_id]));

        // 2. Hovering `#fl` (non-floated `::first-letter`) also requires relayout.
        let hover_fl = compute_styles(
            &doc,
            &[sheet.clone()],
            vp,
            &InteractionState {
                hovered: std::collections::HashSet::from([fl_id]),
                ..Default::default()
            },
        );
        assert!(!is_paint_only_change(&base[&fl_id], &hover_fl[&fl_id]));

        // 3. Hovering descendant `#s` inside `#p::first-line` is caught by
        //    `affects_typographic_pseudo_runs`, while unrelated `#other` is not.
        let hover_s = compute_styles(
            &doc,
            &[sheet.clone()],
            vp,
            &InteractionState {
                hovered: std::collections::HashSet::from([s_id]),
                ..Default::default()
            },
        );
        let changed_s = HashMap::from([(s_id, hover_s[&s_id].clone())]);
        assert!(tree.affects_typographic_pseudo_runs(&changed_s));
        let hover_other = compute_styles(
            &doc,
            &[sheet],
            vp,
            &InteractionState {
                hovered: std::collections::HashSet::from([other_id]),
                ..Default::default()
            },
        );
        let changed_other = HashMap::from([(other_id, hover_other[&other_id].clone())]);
        assert!(!tree.affects_typographic_pseudo_runs(&changed_other));

        // 4. Even if `update_paint_styles` is called directly, runs with typographic pseudo
        //    overrides keep their `::first-line` / `::first-letter` styles intact.
        let direct = HashMap::from([
            (p_id, hover_p[&p_id].clone()),
            (s_id, hover_s[&s_id].clone()),
            (fl_id, hover_fl[&fl_id].clone()),
        ]);
        tree.update_paint_styles(&direct);
        fn collect_runs<'a>(node: &'a LayoutNode, out: &mut Vec<&'a TextRun>) {
            out.extend(node.text_runs.iter());
            for ch in &node.children {
                collect_runs(ch, out);
            }
        }
        let mut runs = Vec::new();
        collect_runs(&tree.root, &mut runs);
        let world = runs.iter().find(|r| r.text == "world").expect("world run");
        assert_eq!(world.style.color, ferrum_css::CssColor::rgb(255, 0, 0));
        assert_eq!(world.style.font_size, 32.0);
        assert_eq!(world.style.line_height, 40.0);
        let d = runs.iter().find(|r| r.text == "D").expect("D first-letter run");
        assert_eq!(d.style.color, ferrum_css::CssColor::rgb(0, 128, 0));
        assert_eq!(d.style.font_size, 28.0);
    }

    #[test]
    fn inline_level_list_items_generate_markers_and_preserve_list_numbering() {
        use ferrum_css::{InteractionState, MediaViewport, compute_styles, parse_stylesheet};
        use ferrum_html::parse_html;

        let html = r#"<!doctype html>
            <ul id="u1">
                <li id="u_ifrl" style="display: inline flow-root list-item">item</li>
                <li id="u_il" style="display: inline list-item">second</li>
            </ul>
            <ol id="o1">
                <li id="o_1">one</li>
                <li id="o_2" style="display: inline flow-root list-item">two</li>
                <li id="o_3" style="float: left">three</li>
                <div style="display: contents">
                    <li id="o_4" style="display: inline list-item">four</li>
                </div>
                <span><li id="o_5" style="display: inline flow-root list-item">five</li></span>
                <li id="o_6" style="position: absolute; left: 200px; top: 0">six</li>
                <li id="o_7">seven
                    <ol id="o_nested">
                        <li id="on_1" style="display: inline flow-root list-item">sub1</li>
                        <li id="on_2">sub2</li>
                    </ol>
                </li>
                <li id="o_8">eight</li>
            </ol>
            <ol id="o_empty">
                <li id="oe_1" style="display: inline flow-root list-item"></li>
            </ol>
            <ol id="o_pseudo">
                <li id="op_mid" style="display: inline flow-root list-item">mid</li>
            </ol>
        "#;
        let css = r#"
            #o_pseudo::before { content: "pre"; display: inline flow-root list-item; }
            #o_pseudo::after { content: "post"; display: list-item; }
        "#;
        let doc = parse_html(html);
        let sheet = parse_stylesheet(css);
        let vp = MediaViewport {
            width: 800.0,
            height: 600.0,
            dark_mode: false,
            reduced_motion: false,
        };
        let styles = compute_styles(&doc, &[sheet], vp, &InteractionState::default());
        let mut fonts = FontSystem::new();
        let tree = build_layout_tree(LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &HashMap::new(),
            viewport_w: 800.0,
            viewport_h: 600.0,
        });

        fn find_by_dom<'a>(node: &'a LayoutNode, id: NodeId) -> Option<&'a LayoutNode> {
            if node.dom_node == Some(id) {
                return Some(node);
            }
            for ch in &node.children {
                if let Some(found) = find_by_dom(ch, id) {
                    return Some(found);
                }
            }
            None
        }

        let u_ifrl = find_by_dom(&tree.root, doc.get_element_by_id("u_ifrl").unwrap())
            .expect("u_ifrl node");
        let (mx, my, mtext) = u_ifrl
            .list_marker
            .as_ref()
            .expect("inline flow-root list-item must generate a bullet marker");
        assert_eq!(mtext, "•");
        assert!(
            *mx < u_ifrl.dims.border_box().x,
            "marker x ({mx}) must sit outside border-start ({})",
            u_ifrl.dims.border_box().x
        );
        let item_baseline = u_ifrl.text_runs[0].baseline_y;
        assert!(
            (*my - item_baseline).abs() < 0.5,
            "marker baseline ({my}) must align with first line baseline ({item_baseline})"
        );

        let u_il = find_by_dom(&tree.root, doc.get_element_by_id("u_il").unwrap())
            .expect("u_il node");
        assert_eq!(
            u_il.list_marker.as_ref().map(|m| m.2.as_str()),
            Some("•"),
            "inline list-item must generate a bullet marker"
        );

        for (id_name, expected) in [
            ("o_1", "1."),
            ("o_2", "2."),
            ("o_3", "3."),
            ("o_4", "4."),
            ("o_5", "5."),
            ("o_6", "6."),
            ("o_7", "7."),
            ("on_1", "1."),
            ("on_2", "2."),
            ("o_8", "8."),
        ] {
            let n = find_by_dom(&tree.root, doc.get_element_by_id(id_name).unwrap())
                .unwrap_or_else(|| panic!("missing node {id_name}"));
            assert_eq!(
                n.list_marker.as_ref().map(|m| m.2.as_str()),
                Some(expected),
                "unexpected marker for #{id_name}"
            );
        }

        let oe_1 = find_by_dom(&tree.root, doc.get_element_by_id("oe_1").unwrap())
            .expect("empty inline list-item");
        assert_eq!(oe_1.list_marker.as_ref().map(|m| m.2.as_str()), Some("1."));
        assert!(
            oe_1.dims.content.height > 0.0,
            "empty inline flow-root list-item with outside marker must have non-zero line height"
        );

        let o_pseudo = find_by_dom(&tree.root, doc.get_element_by_id("o_pseudo").unwrap())
            .expect("o_pseudo");
        let pseudo_markers: Vec<&str> = o_pseudo
            .children
            .iter()
            .filter_map(|c| c.list_marker.as_ref().map(|m| m.2.as_str()))
            .collect();
        assert_eq!(pseudo_markers, vec!["1.", "2.", "3."]);
    }

    /// Comparison of two laid-out trees. Structure must match exactly;
    /// positions and sizes may differ only by float accumulation noise:
    /// reused subtrees shift rigidly (one addend per box) while a cold
    /// rebuild re-associates every sum. At page scale that stays below
    /// 1e-4 px — two orders under the integer pixel rounding used by paint.
    fn cmp_close(name: &str, path: &str, x: f32, y: f32) -> Result<(), String> {
        if (x - y).abs() <= 1e-3 {
            Ok(())
        } else {
            Err(format!("{path}: {name} {x} vs {y}"))
        }
    }

    fn compare_layout_trees(
        a: &LayoutNode,
        b: &LayoutNode,
        path: &mut String,
        doc: Option<&ferrum_html::Document>,
    ) -> Result<(), String> {
        if a.dom_node != b.dom_node {
            return Err(format!("{path}: dom {:?} vs {:?}", a.dom_node, b.dom_node));
        }
        if a.pseudo_origin != b.pseudo_origin {
            return Err(format!("{path}: pseudo_origin mismatch"));
        }
        if let (Some(doc), Some(id)) = (doc, a.dom_node) {
            if let Some(el) = doc.as_element(id) {
                let _ = std::fmt::write(path, format_args!(" [{}.{:?}]", el.tag_name, el.classes));
            }
        }
        let (da, db) = (&a.dims, &b.dims);
        for (name, x, y) in [
            ("content.x", da.content.x, db.content.x),
            ("content.y", da.content.y, db.content.y),
            ("content.w", da.content.width, db.content.width),
            ("content.h", da.content.height, db.content.height),
            ("pad.left", da.padding.left, db.padding.left),
            ("pad.top", da.padding.top, db.padding.top),
            ("pad.right", da.padding.right, db.padding.right),
            ("pad.bottom", da.padding.bottom, db.padding.bottom),
            ("bor.left", da.border.left, db.border.left),
            ("bor.top", da.border.top, db.border.top),
            ("mar.left", da.margin.left, db.margin.left),
            ("mar.top", da.margin.top, db.margin.top),
            ("mar.right", da.margin.right, db.margin.right),
            ("mar.bottom", da.margin.bottom, db.margin.bottom),
        ] {
            cmp_close(name, path, x, y)?;
        }
        if a.text_runs.len() != b.text_runs.len() {
            return Err(format!("{path}: runs {} vs {}", a.text_runs.len(), b.text_runs.len()));
        }
        for (ra, rb) in a.text_runs.iter().zip(&b.text_runs) {
            if ra.text != rb.text
                || ra.text_node != rb.text_node
                || ra.style_node != rb.style_node
                || (ra.rect.x - rb.rect.x).abs() > 1e-3
                || (ra.rect.y - rb.rect.y).abs() > 1e-3
                || (ra.rect.width - rb.rect.width).abs() > 1e-3
                || (ra.rect.height - rb.rect.height).abs() > 1e-3
                || (ra.baseline_y - rb.baseline_y).abs() > 1e-3
                || ra.style != rb.style
            {
                return Err(format!("{path}: run '{}' geometry mismatch", ra.text));
            }
        }
        if let (Some(ma), Some(mb)) = (a.list_marker.as_ref(), b.list_marker.as_ref()) {
            if (ma.0 - mb.0).abs() > 1e-3 || (ma.1 - mb.1).abs() > 1e-3 || ma.2 != mb.2 {
                return Err(format!("{path}: list_marker mismatch"));
            }
        } else if a.list_marker.is_some() != b.list_marker.is_some() {
            return Err(format!("{path}: list_marker presence mismatch"));
        }
        let tb = |r: &Option<Rect>, o: &Option<Rect>| -> bool {
            match (r, o) {
                (Some(x), Some(y)) => (x.x - y.x).abs() <= 1e-3 && (x.y - y.y).abs() <= 1e-3
                    && (x.width - y.width).abs() <= 1e-3 && (x.height - y.height).abs() <= 1e-3,
                (None, None) => true,
                _ => false,
            }
        };
        let opt_close = |x: Option<f32>, y: Option<f32>| -> bool {
            match (x, y) {
                (Some(x), Some(y)) => (x - y).abs() <= 1e-3,
                (None, None) => true,
                _ => false,
            }
        };
        if a.is_fixed != b.is_fixed
            || a.bfc_item != b.bfc_item
            || a.has_oof != b.has_oof
            || !opt_close(a.last_baseline, b.last_baseline)
            || !opt_close(a.natural_height, b.natural_height)
            || !tb(&a.text_bounds, &b.text_bounds)
            || (a.grid_extent[0] - b.grid_extent[0]).abs() > 1e-3
            || (a.grid_extent[1] - b.grid_extent[1]).abs() > 1e-3
            || (a.applied_offset.0 - b.applied_offset.0).abs() > 1e-3
            || (a.applied_offset.1 - b.applied_offset.1).abs() > 1e-3
            || (a.applied_transform.0 - b.applied_transform.0).abs() > 1e-3
            || (a.applied_transform.1 - b.applied_transform.1).abs() > 1e-3
            || a.reuse != b.reuse
        {
            return Err(format!("{path}: bookkeeping mismatch"));
        }
        if a.children.len() != b.children.len() {
            return Err(format!("{path}: children {} vs {}", a.children.len(), b.children.len()));
        }
        for (i, (ca, cb)) in a.children.iter().zip(&b.children).enumerate() {
            let cut = path.len();
            path.push_str(&format!("/{i}:{}", ca.dom_node.map_or(0, |n| n.0)));
            compare_layout_trees(ca, cb, path, doc)?;
            path.truncate(cut);
        }
        Ok(())
    }

    /// Shared driver: applies DOM mutations, re-cascades, runs the
    /// incremental update, and verifies the result against a cold rebuild.
    struct IncrementalHarness {
        doc: ferrum_html::Document,
        sheet: ferrum_css::Stylesheet,
        fonts: FontSystem,
        images: HashMap<String, ImageResource>,
        cache: TextLayoutCache,
        tree: Option<LayoutTree>,
        viewport: (f32, f32),
        rebuilds: usize,
        prev_styles: Option<HashMap<NodeId, ComputedStyle>>,
    }

    impl IncrementalHarness {
        fn new(html: &str, css: &str) -> Self {
            let doc = parse_html(html);
            let sheet = parse_stylesheet(css);
            let mut fonts = FontSystem::new();
            let images = HashMap::new();
            let styles = compute_styles(
                &doc,
                &[sheet.clone()],
                MediaViewport { width: 800., height: 600., ..Default::default() },
                &InteractionState::default(),
            );
            let mut cache = TextLayoutCache::default();
            let mut tree = cache.build(LayoutContext {
                doc: &doc,
                styles: &styles,
                fonts: &mut fonts,
                images: &images,
                viewport_w: 800.,
                viewport_h: 600.,
            });
            let fp = compute_fingerprint(
                &LayoutContext {
                    doc: &doc,
                    styles: &styles,
                    fonts: &mut fonts,
                    images: &images,
                    viewport_w: 800.,
                    viewport_h: 600.,
                },
                &[],
                0,
                &InteractionState::default(),
                false,
                false,
            );
            tree.fingerprint = Some(fp);
            Self {
            doc,
            sheet,
            fonts,
            images,
            cache,
            tree: Some(tree),
            viewport: (800., 600.),
            rebuilds: 0,
            prev_styles: None,
        }
        }

        /// Recascades and updates incrementally, falling back to a full
        /// rebuild when `update_layout_tree` refuses. Always verifies the
        /// final tree against a cold build.
        fn step(&mut self) {
            let styles = compute_styles(
                &self.doc,
                &[self.sheet.clone()],
                MediaViewport {
                    width: self.viewport.0,
                    height: self.viewport.1,
                    ..Default::default()
                },
                &InteractionState::default(),
            );
            let fp = {
                let probe = LayoutContext {
                    doc: &self.doc,
                    styles: &styles,
                    fonts: &mut self.fonts,
                    images: &self.images,
                    viewport_w: self.viewport.0,
                    viewport_h: self.viewport.1,
                };
                compute_fingerprint(&probe, &[], 0, &InteractionState::default(), false, false)
            };
            let mut tree = self.tree.take().expect("harness tree");
            if update_layout_tree(
                &mut tree,
                LayoutContext {
                    doc: &self.doc,
                    styles: &styles,
                    fonts: &mut self.fonts,
                    images: &self.images,
                    viewport_w: self.viewport.0,
                    viewport_h: self.viewport.1,
                },
                Some(&mut self.cache),
                &fp,
                self.prev_styles.as_ref(),
            )
            .is_ok()
            {
                tree.fingerprint = Some(fp.clone());
            } else {
                self.rebuilds += 1;
                tree = self.cache.build(LayoutContext {
                    doc: &self.doc,
                    styles: &styles,
                    fonts: &mut self.fonts,
                    images: &self.images,
                    viewport_w: self.viewport.0,
                    viewport_h: self.viewport.1,
                });
                tree.fingerprint = Some(fp);
            }
            // The update must agree with a cold rebuild on every box.
            let mut cold_fonts = FontSystem::new();
            let cold = build_layout_tree(LayoutContext {
                doc: &self.doc,
                styles: &styles,
                fonts: &mut cold_fonts,
                images: &self.images,
                viewport_w: self.viewport.0,
                viewport_h: self.viewport.1,
            });
            assert!(
                (tree.content_height - cold.content_height).abs() <= 1e-3,
                "content_height {} vs {} diverged after {} rebuilds",
                tree.content_height,
                cold.content_height,
                self.rebuilds
            );
            let mut path = String::from("root");
            if let Err(msg) = compare_layout_trees(&tree.root, &cold.root, &mut path, Some(&self.doc)) {
                panic!("incremental layout diverged from full rebuild: {msg}");
            }
            assert_eq!(tree.node_bounds.len(), cold.node_bounds.len(), "node_bounds keys diverged");
            for (id, r) in &tree.node_bounds {
                let cr = cold.node_bounds.get(id).unwrap_or_else(|| {
                    panic!("node_bounds missing {id:?}");
                });
                assert!(
                    (r.x - cr.x).abs() <= 1e-3
                        && (r.y - cr.y).abs() <= 1e-3
                        && (r.width - cr.width).abs() <= 1e-3
                        && (r.height - cr.height).abs() <= 1e-3,
                    "node_bounds[{id:?}] {r:?} vs {cr:?} diverged"
                );
            }
            self.tree = Some(tree);
            self.prev_styles = Some(styles);
        }
    }

    fn make_test_card(doc: &mut ferrum_html::Document, k: usize) -> ferrum_html::NodeId {
        use ferrum_html::Namespace;
        let card = doc.create_element("article", Namespace::Html, vec![]);
        doc.set_attribute(card, "class", "card");
        let thumb = doc.create_element("div", Namespace::Html, vec![]);
        doc.set_attribute(thumb, "class", "thumb");
        doc.append_child(card, thumb);
        let body = doc.create_element("div", Namespace::Html, vec![]);
        doc.set_attribute(body, "class", "body");
        let h3 = doc.create_element("h3", Namespace::Html, vec![]);
        doc.set_text_content(h3, &format!("Item {k} title"));
        doc.append_child(body, h3);
        let p = doc.create_element("p", Namespace::Html, vec![]);
        doc.set_text_content(p, &format!("Description number {k} wraps onto a second line of text here."));
        doc.append_child(body, p);
        doc.append_child(card, body);
        card
    }

    const HARNESS_CSS: &str = r#"
        body { margin: 8px; }
        .card { display: flex; gap: 6px; border-bottom: 1px solid #ddd; padding: 4px; }
        .thumb { width: 40px; height: 30px; flex: none; background: #eee; }
        .body { flex: 1; min-width: 0; }
        h3 { margin: 0; font-size: 14px; }
        p { margin: 2px 0; color: #666; }
        .float { float: left; width: 30px; height: 20px; background: #ccf; }
        .rel { position: relative; top: 2px; }
        .abs { position: absolute; top: 4px; left: 6px; background: #fdc; }
        .absbox { position: relative; }
        .list-padded { padding: 6px; }
        .grid { display: grid; grid-template-columns: 1fr 1fr; }
        .tbl { display: table; width: 100%; }
        .row { display: table-row; }
        .cell { display: table-cell; padding: 2px; }
    "#;

    /// Appending feed doses must produce bit-identical trees to cold rebuilds.
    #[test]
    fn incremental_append_matches_full_rebuild() {
        let html = r#"<body><main id="list"></main><div id="sentinel"></div></body>"#;
        let mut h = IncrementalHarness::new(html, HARNESS_CSS);
        for k in 0..40 {
            let list = h.doc.get_element_by_id("list").unwrap();
            let card = make_test_card(&mut h.doc, k);
            h.doc.append_child(list, card);
            h.step();
        }
        h.step();
        assert_eq!(h.rebuilds, 0, "append-only sequence must never fall back");
    }

    /// Random mutation sequences (insert/remove/move/text/class/style width,
    /// floats, absolute boxes, grid/table containers) must keep the
    /// incremental result bit-identical to a full rebuild. Unsupported
    /// situations fall back to a rebuild, which is compared the same way.
    #[test]
    fn incremental_random_mutations_match_full_rebuild() {
        let html = r#"<body><div id="wrap" class="absbox"><div id="list"></div>\
            <div id="alt" class="grid"></div>\
            <div class="tbl"><div class="row"><div class="cell" id="cell">cell</div></div></div>\
            <div id="sentinel" class="rel">end</div></div></body>"#;
        for seed in 0..8u64 {
            let mut h = IncrementalHarness::new(html, HARNESS_CSS);
            let mut rng = Lcg::new(seed.wrapping_mul(0x9E3779B97F4A7C15).wrapping_add(1));
            let mut cards: Vec<ferrum_html::NodeId> = Vec::new();
            let mut next_card = 0usize;
            for _ in 0..48 {
                match rng.below(9) {
                    0 | 1 => {
                        let list = h.doc.get_element_by_id("list").unwrap();
                        let card = make_test_card(&mut h.doc, next_card);
                        next_card += 1;
                        h.doc.append_child(list, card);
                        cards.push(card);
                    }
                    2 if !cards.is_empty() => {
                        let at = rng.below(cards.len());
                        let card = make_test_card(&mut h.doc, next_card);
                        next_card += 1;
                        let list = h.doc.get_element_by_id("list").unwrap();
                        let kids = h.doc.flat_children(list);
                        let before = kids.get(at.min(kids.len().saturating_sub(1))).copied();
                        h.doc.insert_before(list, card, before);
                        cards.push(card);
                    }
                    3 if !cards.is_empty() => {
                        let at = rng.below(cards.len());
                        let card = cards.swap_remove(at);
                        h.doc.detach(card);
                    }
                    4 if !cards.is_empty() => {
                        let at = rng.below(cards.len());
                        let card = cards[at];
                        let list = h.doc.get_element_by_id("list").unwrap();
                        let alt = h.doc.get_element_by_id("alt").unwrap();
                        let kids = h.doc.flat_children(list);
                        if kids.iter().copied().any(|c| c != card) {
                            let to_alt = rng.below(2) == 0;
                            h.doc.detach(card);
                            let host = if to_alt { alt } else { list };
                            h.doc.append_child(host, card);
                        }
                    }
                    5 if !cards.is_empty() => {
                        let at = rng.below(cards.len());
                        let card = cards[at];
                        h.doc.set_text_content(card, &format!("card {} relabel", at));
                    }
                    6 if !cards.is_empty() => {
                        let at = rng.below(cards.len());
                        let card = cards[at];
                        let kind = rng.below(3);
                        let cls = match kind {
                            0 => "card rel",
                            1 => "card list-padded",
                            _ => "card absbox",
                        };
                        h.doc.set_attribute(card, "class", cls);
                    }
                    7 if !cards.is_empty() => {
                        let at = rng.below(cards.len());
                        let card = cards[at];
                        let w = 60 + rng.below(160);
                        h.doc.set_attribute(card, "style", &format!("width:{w}px"));
                    }
                    8 if !cards.is_empty() => {
                        let at = rng.below(cards.len());
                        let card = cards[at];
                        use ferrum_html::Namespace;
                        if rng.below(2) == 0 {
                            let f = h.doc.create_element("div", Namespace::Html, vec![]);
                            h.doc.set_attribute(f, "class", "float");
                            h.doc.append_child(card, f);
                        } else {
                            let a = h.doc.create_element("div", Namespace::Html, vec![]);
                            h.doc.set_attribute(a, "class", "abs");
                            h.doc.set_text_content(a, "abs");
                            h.doc.append_child(card, a);
                        }
                    }
                    _ => {}
                }
                h.step();
            }
            let steps_left = 6;
            for _ in 0..steps_left {
                h.step();
            }
            eprintln!("seed {seed}: rebuilds={}", h.rebuilds);
        }
    }

    /// Sibling-selector cascade: restyling a descendant through a preceding
    /// sibling's class (no DOM stamps inside the styled subtree) must not be
    /// masked by wholesale subtree reuse (Codex P1 scenario).
    #[test]
    fn incremental_sibling_selector_restyle_matches_rebuild() {
        let css = r#"
            body { margin: 8px; }
            #box { height: 20px; background: #eee; }
            .active + main #box { height: 80px; background: #fcc; }
            main { padding: 4px; }
        "#;
        let html = r#"<body><div id="trigger"></div><main id="main"><div id="box">text</div></main><footer>f</footer></body>"#;
        let mut h = IncrementalHarness::new(html, css);
        {
            let trigger = h.doc.get_element_by_id("trigger").unwrap();
            h.doc.set_attribute(trigger, "class", "active");
        }
        h.step();
        {
            let trigger = h.doc.get_element_by_id("trigger").unwrap();
            h.doc.set_attribute(trigger, "class", "");
        }
        h.step();
        {
            let trigger = h.doc.get_element_by_id("trigger").unwrap();
            h.doc.set_attribute(trigger, "class", "active");
        }
        // A later append must still see the restyled box.
        let list = h.doc.get_element_by_id("main").unwrap();
        let card = make_test_card(&mut h.doc, 1);
        h.doc.append_child(list, card);
        h.step();
    }

    /// Root inline style, multicolumn contents, and list marker removal:
    /// unsupported-formatting and stale-state paths must match a rebuild.
    #[test]
    fn incremental_root_multicol_and_marker_match_rebuild() {
        let css = r#"
            body { margin: 6px; }
            main { column-count: 2; }
            li { margin: 2px 0; }
        "#;
        let html = r#"<body><main id="cols"><p>first column text</p><p>second column text</p></main>            <ol id="the-list"><li id="item">one</li><li id="item2">two</li></ol></body>"#;
        let mut h = IncrementalHarness::new(html, css);
        // Multicolumn text change.
        {
            let cols = h.doc.get_element_by_id("cols").unwrap();
            let kids = h.doc.flat_children(cols);
            if let Some(&first) = kids.first() {
                h.doc.set_text_content(first, "rewritten column text");
            }
        }
        h.step();
        // Root-level inline style change (width on html via style attribute).
        {
            let root_el = h.doc.document_element().unwrap();
            h.doc.set_attribute(root_el, "style", "width:300px");
        }
        h.step();
        // List marker removal: switch the item off the list.
        {
            let item = h.doc.get_element_by_id("item").unwrap();
            h.doc.set_attribute(item, "style", "list-style-type:none;display:block");
        }
        h.step();
        {
            let item2 = h.doc.get_element_by_id("item2").unwrap();
            h.doc.set_attribute(item2, "class", "not-a-list-item-anymore");
        }
        h.step();
    }

    /// Relative-positioned inline ancestors with atomic inline children:
    /// appending an unrelated sibling must not shift the inline-block
    /// (Codex inline-insets scenario). Only blocks containing the flattened
    /// relative inline relayout; the rest of the update stays incremental
    /// and must still match a cold rebuild.
    #[test]
    fn incremental_relative_inline_ancestor_matches_rebuild() {
        let css = r#"
            body { margin: 8px; }
            .rel-span { position: relative; top: 10px; }
            .block { padding: 4px; }
        "#;
        let html = r#"<body><div class="block" id="holder">            <span class="rel-span" id="relspan"><span id="inner" style="display:inline-block;width:10px;height:10px"></span>text</span>            </div><div id="tail">tail</div></body>"#;
        let mut h = IncrementalHarness::new(html, css);
        {
            let tail = h.doc.get_element_by_id("tail").unwrap();
            let sib = h.doc.create_element("div", ferrum_html::Namespace::Html, vec![]);
            h.doc.set_text_content(sib, "appended sibling");
            h.doc.append_child(tail, sib);
        }
        h.step();
        {
            let holder = h.doc.get_element_by_id("holder").unwrap();
            let sib = h.doc.create_element("div", ferrum_html::Namespace::Html, vec![]);
            h.doc.set_text_content(sib, "second appended sibling");
            h.doc.append_child(holder, sib);
        }
        h.step();
        {
            let rel = h.doc.get_element_by_id("relspan").unwrap();
            h.doc.set_attribute(rel, "style", "position:relative;top:14px;left:5px");
        }
        h.step();
        assert_eq!(
            h.rebuilds, 0,
            "inline-relative pages must update incrementally instead of rebuilding"
        );
    }

    /// A float environment change (height/clearance/removal) must not mask
    /// stale reused line wrapping or BFC narrowing, and must stay incremental.
    #[test]
    fn incremental_float_environment_matches_rebuild_without_full_fallback() {
        let css = r#"
            body { margin: 8px; font: 16px/20px monospace; }
            .fl { float: left; width: 80px; height: 60px; background: #ccf; }
            .fl.tall { height: 140px; }
            .fl.off { float: none; width: 100px; height: 12px; }
            p { margin: 0; }
        "#;
        let html = r#"<body><div id="fl" class="fl"></div>\
            <div id="side"><p id="wrap">word word word word word word word word word word \
            word word word word word word word word word word word word word word word word</p></div>\
            <div id="below">below</div><div id="list"></div></body>"#;
        let mut h = IncrementalHarness::new(html, css);
        h.step();
        let fl = h.doc.get_element_by_id("fl").unwrap();
        let list = h.doc.get_element_by_id("list").unwrap();
        let card = make_test_card(&mut h.doc, 1);
        h.doc.append_child(list, card);
        h.step();
        assert_eq!(h.rebuilds, 0, "append beside a float stays incremental");
        {
            h.doc.set_attribute(fl, "class", "fl tall");
        }
        h.step();
        assert_eq!(h.rebuilds, 0, "float height change stays incremental");
        {
            let side = h.doc.get_element_by_id("side").unwrap();
            let extra = h.doc.create_element("div", ferrum_html::Namespace::Html, vec![]);
            h.doc.set_text_content(extra, "inserted before side");
            h.doc.insert_before(h.doc.body().unwrap(), extra, Some(side));
        }
        h.step();
        assert_eq!(h.rebuilds, 0, "insert before a float stays incremental");
        {
            h.doc.set_attribute(fl, "class", "fl off");
        }
        h.step();
        assert_eq!(h.rebuilds, 0, "float removal stays incremental");
        let card = make_test_card(&mut h.doc, 2);
        h.doc.append_child(list, card);
        h.step();
        assert_eq!(h.rebuilds, 0);
    }

    /// `ch` lengths are resolved for incremental passes from the same private
    /// styles copy as full builds, so changed fonts/widths stay bit-identical
    /// to a cold rebuild without a full fallback.
    #[test]
    fn incremental_ch_dimensions_match_rebuild_without_full_fallback() {
        let css = r#"
            body { margin: 8px; font-family: monospace; font-size: 16px; }
            .ch { width: 20ch; height: 2ch; background: #eee; }
            .ch.wide { width: 30ch; }
            .ch2 { width: 8ch; }
        "#;
        let html = r#"<body><div id="box" class="ch">text</div>\
            <div id="fontmix"><span style="font-size:18px">x</span><div id="ch2" class="ch2">y</div></div>\
            <div id="list"></div></body>"#;
        let mut h = IncrementalHarness::new(html, css);
        h.step();
        let box_id = h.doc.get_element_by_id("box").unwrap();
        let list = h.doc.get_element_by_id("list").unwrap();
        {
            h.doc.set_attribute(box_id, "class", "ch wide");
        }
        h.step();
        assert_eq!(h.rebuilds, 0, "ch width change stays incremental");
        let card = make_test_card(&mut h.doc, 1);
        h.doc.append_child(list, card);
        h.step();
        {
            let body = h.doc.body().unwrap();
            h.doc.set_attribute(body, "style", "font-size:21px");
        }
        h.step();
        assert_eq!(h.rebuilds, 0, "ch re-resolution for changed fonts stays incremental");
        {
            h.doc.set_attribute(box_id, "class", "ch");
        }
        h.step();
        assert_eq!(h.rebuilds, 0);
    }

    /// Minimal xorshift-free LCG for reproducible mutation sequences.
    struct Lcg(u64);
    impl Lcg {
        fn new(seed: u64) -> Self {
            Lcg(seed | 1)
        }
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() >> 33) as usize % n.max(1)
        }
    }

    /// Feed-style dose benchmark for a full layout pass: `BASE` cards, then
    /// `DOSES` doses of `DOSE` cards, one full `TextLayoutCache::build` per
    /// dose — the same path the engine takes after appending content. Every
    /// dose is verified against a cold `build_layout_tree`, and the tail
    /// walks (`record_bounds`, `stacking::prepare`) are timed standalone on
    /// the finished tree to show their share of the pass.
    #[test]
    #[ignore = "manual performance comparison, run in release mode"]
    fn bench_feed_dose_layout() {
        const DOSE: usize = 20;
        const DOSES: usize = 16;
        const CSS: &str = r#"
            body { margin: 8px; }
            .card { display: flex; gap: 12px; border-bottom: 1px solid #e5e5e5; }
            .thumb { width: 96px; height: 64px; flex: none; }
            .body { flex: 1; min-width: 0; }
            h3 { margin: 0 0 6px; font-size: 16px; }
            p { margin: 0; color: #666; }
            .meta { margin-top: 6px; font-size: 12px; color: #999; }
        "#;
        fn push_card(html: &mut String, k: usize) {
            html.push_str(&format!(
                "<article class=card><div class=thumb></div><div class=body>\
                 <h3>Item {k} title</h3><p>Description number {k} with some ordinary \
                 words to wrap onto a second line of text.</p>\
                 <div class=meta>author{k} \u{b7} {} views</div></div></article>",
                k * 37
            ));
        }
        fn append_card(doc: &mut Document, list: NodeId, k: usize) {
            let card = doc.create_element("article", ferrum_html::Namespace::Html, vec![]);
            doc.set_attribute(card, "class", "card");
            let thumb = doc.create_element("div", ferrum_html::Namespace::Html, vec![]);
            doc.set_attribute(thumb, "class", "thumb");
            doc.append_child(card, thumb);
            let body = doc.create_element("div", ferrum_html::Namespace::Html, vec![]);
            doc.set_attribute(body, "class", "body");
            let h3 = doc.create_element("h3", ferrum_html::Namespace::Html, vec![]);
            doc.set_text_content(h3, &format!("Item {k} title"));
            doc.append_child(body, h3);
            let p = doc.create_element("p", ferrum_html::Namespace::Html, vec![]);
            doc.set_text_content(
                p,
                &format!(
                    "Description number {k} with some ordinary words to wrap \
                     onto a second line of text."
                ),
            );
            doc.append_child(body, p);
            let meta = doc.create_element("div", ferrum_html::Namespace::Html, vec![]);
            doc.set_attribute(meta, "class", "meta");
            doc.set_text_content(meta, &format!("author{k} \u{b7} {} views", k * 37));
            doc.append_child(body, meta);
            doc.append_child(card, body);
            doc.append_child(list, card);
        }
        let images = HashMap::new();
        for &base in &[200usize, 1000, 2000usize] {
            let mut html = String::from("<!doctype html><body><div id=list>");
            for k in 0..base {
                push_card(&mut html, k);
            }
            html.push_str("</div></body>");
            let mut doc = parse_html(&html);
            let list = doc.get_element_by_id("list").unwrap();
            let mut fonts = FontSystem::new();
            let mut cache = TextLayoutCache::default();
            let mut next = base;
            let mut total = Vec::new();
            let mut bounds = Vec::new();
            let mut stack = Vec::new();
            let mut incremental = Vec::new();
            // Persistent tree for the incremental path: the first dose
            // builds it fully, the rest update it in place.
            let fp = Some(compute_fingerprint(
                &LayoutContext {
                    doc: &doc,
                    styles: &HashMap::new(),
                    fonts: &mut fonts,
                    images: &images,
                    viewport_w: 1280.,
                    viewport_h: 900.,
                },
                &[],
                0,
                &InteractionState::default(),
                false,
                false,
            ));
            let mut inc_tree: Option<LayoutTree> = None;
            let mut prev_styles: Option<HashMap<NodeId, ComputedStyle>> = None;
            for _ in 0..DOSES {
                for k in next..next + DOSE {
                    append_card(&mut doc, list, k);
                }
                next += DOSE;
                let styles = compute_styles(
                    &doc,
                    &[parse_stylesheet(CSS)],
                    MediaViewport {
                        width: 1280.,
                        height: 900.,
                        ..Default::default()
                    },
                    &InteractionState::default(),
                );
                let t = std::time::Instant::now();
                let mut tree = cache.build(LayoutContext {
                    doc: &doc,
                    styles: &styles,
                    fonts: &mut fonts,
                    images: &images,
                    viewport_w: 1280.,
                    viewport_h: 900.,
                });
                total.push(t.elapsed().as_micros() as usize);
                let dose_prev_styles = prev_styles.take();
                // Incremental pass on the persistent tree, timed separately.
                let inc_ctx = LayoutContext {
                    doc: &doc,
                    styles: &styles,
                    fonts: &mut fonts,
                    images: &images,
                    viewport_w: 1280.,
                    viewport_h: 900.,
                };
                let t = std::time::Instant::now();
                let inc_result = match inc_tree.as_mut() {
                    Some(prev_tree) => update_layout_tree(
                        prev_tree,
                        inc_ctx,
                        Some(&mut cache),
                        fp.as_ref().unwrap(),
                        dose_prev_styles.as_ref(),
                    )
                    .is_ok(),
                    None => false,
                };
                incremental.push(t.elapsed().as_micros() as usize);
                prev_styles = Some(styles.clone());
                if inc_result {
                    let mut prev = inc_tree.take().unwrap();
                    prev.fingerprint = fp.clone();
                    inc_tree = Some(prev);
                } else {
                    // First pass (or a refusal): build fully and continue.
                    let mut fresh = cache.build(LayoutContext {
                        doc: &doc,
                        styles: &styles,
                        fonts: &mut fonts,
                        images: &images,
                        viewport_w: 1280.,
                        viewport_h: 900.,
                    });
                    fresh.fingerprint = fp.clone();
                    inc_tree = Some(fresh);
                }
                let t = std::time::Instant::now();
                let mut node_bounds = HashMap::new();
                let mut max_y = 900.;
                record_bounds(&mut tree.root, &mut node_bounds, &mut max_y, false, None);
                bounds.push(t.elapsed().as_micros() as usize);
                let t = std::time::Instant::now();
                let dialogs = Vec::new();
                let prepared = crate::stacking::prepare(&tree.root, &dialogs);
                stack.push(t.elapsed().as_micros() as usize);
                std::hint::black_box(prepared);
                // The pass must agree with a cold build on every dose.
                let cold = build_layout_tree(LayoutContext {
                    doc: &doc,
                    styles: &styles,
                    fonts: &mut fonts,
                    images: &images,
                    viewport_w: 1280.,
                    viewport_h: 900.,
                });
                assert_eq!(tree.node_bounds, cold.node_bounds, "base={base}");
                // The incremental tree must agree with the cold rebuild too.
                if let Some(prev) = inc_tree.as_ref() {
                    assert!(
                        (prev.content_height - cold.content_height).abs() <= 1e-3,
                        "incremental content_height diverged (base={base})"
                    );
                    assert_eq!(
                        prev.node_bounds.len(),
                        cold.node_bounds.len(),
                        "incremental bounds keys diverged (base={base})"
                    );
                    for (id, r) in &prev.node_bounds {
                        let cr = cold.node_bounds.get(id).expect("missing incremental bounds");
                        assert!(
                            (r.x - cr.x).abs() <= 1e-3
                                && (r.y - cr.y).abs() <= 1e-3
                                && (r.width - cr.width).abs() <= 1e-3
                                && (r.height - cr.height).abs() <= 1e-3,
                            "incremental bounds[{id:?}] {r:?} vs {cr:?} (base={base})"
                        );
                    }
                    let mut path = String::from("root");
                    if let Err(msg) = compare_layout_trees(&prev.root, &cold.root, &mut path, Some(&doc)) {
                        panic!("incremental bench diverged (base={base}): {msg}");
                    }
                }
            }
            let report = |name: &str, mut v: Vec<usize>| {
                v.sort_unstable();
                eprintln!(
                    "feed-layout base={base} {name} med={}us p90={}us max={}us",
                    v[v.len() / 2],
                    v[v.len() * 9 / 10],
                    v[v.len() - 1],
                );
            };
            eprintln!("feed-layout base={base} text_hits={}", cache.reused_blocks());
            report("total", std::mem::take(&mut total));
            report("incremental", std::mem::take(&mut incremental));
            report("record_bounds", std::mem::take(&mut bounds));
            report("stacking_prepare", std::mem::take(&mut stack));
        }
    }
}
