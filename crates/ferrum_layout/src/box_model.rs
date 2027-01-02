//! CSS Box Model geometry, LayoutNode tree, and inline text run definitions.

use ferrum_css::ComputedStyle;
use ferrum_html::NodeId;
use std::cell::Cell;
use std::collections::HashMap;

thread_local! {
    /// Layout epoch of an in-progress layout pass. `translate_subtree` stamps
    /// `moved_epoch` with it so delta capture can refresh reused boxes that
    /// were moved by a fresh ancestor or visual placement pass.
    static ACTIVE_LAYOUT_EPOCH: Cell<u64> = const { Cell::new(0) };
}

/// Sets the active layout epoch and returns the previous value.
pub(crate) fn set_active_layout_epoch(epoch: u64) -> u64 {
    ACTIVE_LAYOUT_EPOCH.with(|cell| cell.replace(epoch))
}

fn active_layout_epoch() -> u64 {
    ACTIVE_LAYOUT_EPOCH.with(Cell::get)
}

/// Borrow per-element scroll positions in CSS pixels. Existing Y-only
/// clients can pass their map directly. A horizontal map is only consulted
/// when at least one element has a non-zero horizontal offset.
pub trait ElementScroll {
    fn vertical(&self) -> &HashMap<NodeId, f32>;
    fn horizontal(&self) -> Option<&HashMap<NodeId, f32>> { None }
}

impl ElementScroll for HashMap<NodeId, f32> {
    fn vertical(&self) -> &HashMap<NodeId, f32> { self }
}

#[derive(Clone, Copy)]
pub struct ScrollAxes<'a> {
    pub x: &'a HashMap<NodeId, f32>,
    pub y: &'a HashMap<NodeId, f32>,
}

impl ElementScroll for ScrollAxes<'_> {
    fn vertical(&self) -> &HashMap<NodeId, f32> { self.y }
    fn horizontal(&self) -> Option<&HashMap<NodeId, f32>> {
        (!self.x.is_empty()).then_some(self.x)
    }
}

/// CSS-pixel limits of the area contributing to scroll overflow. Right-to-left
/// or bottom-to-top scrollers can expose content before their client origin.
#[derive(Clone, Copy, Debug)]
pub struct ScrollExtent {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl From<Rect> for ScrollExtent {
    fn from(rect: Rect) -> Self {
        Self {
            left: rect.x,
            top: rect.y,
            right: rect.right(),
            bottom: rect.bottom(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

ferrum_platform::wire_fields!(Rect { x, y, width, height });

impl Rect {
    #[inline]
    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    #[inline]
    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.right() && py >= self.y && py <= self.bottom()
    }

    pub fn expand(&self, e: EdgeSizes) -> Rect {
        Rect {
            x: self.x - e.left,
            y: self.y - e.top,
            width: (self.width + e.left + e.right).max(0.0),
            height: (self.height + e.top + e.bottom).max(0.0),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EdgeSizes {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl EdgeSizes {
    pub fn horizontal(&self) -> f32 {
        self.left + self.right
    }
    pub fn vertical(&self) -> f32 {
        self.top + self.bottom
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Dimensions {
    pub content: Rect,
    pub padding: EdgeSizes,
    pub border: EdgeSizes,
    pub margin: EdgeSizes,
    /// Classic scrollbar gutters reserved inside the border box, between the
    /// padding edge and the border edge. Zero for overlay scrollbars.
    pub scrollbar: EdgeSizes,
}

impl Dimensions {
    pub fn padding_box(&self) -> Rect {
        self.content.expand(self.padding)
    }

    pub fn border_box(&self) -> Rect {
        let pb = self.padding_box();
        Rect {
            x: pb.x - self.border.left - self.scrollbar.left,
            y: pb.y - self.border.top - self.scrollbar.top,
            width: pb.width + self.border.horizontal() + self.scrollbar.horizontal(),
            height: pb.height + self.border.vertical() + self.scrollbar.vertical(),
        }
    }

    pub fn margin_box(&self) -> Rect {
        self.border_box().expand(self.margin)
    }

    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.content.x += dx;
        self.content.y += dy;
    }
}

#[derive(Debug, Clone)]
pub struct TextRun {
    pub text_node: NodeId,
    pub style_node: NodeId,
    pub style: ComputedStyle,
    pub rect: Rect,
    pub baseline_y: f32,
    pub text: String,
    /// Logical (unreversed) post-`text-transform` text when `unicode-bidi: bidi-override` +
    /// `direction: rtl` reversed `text` into visual painting order; used by find-in-page and
    /// selection text extraction so logical search strings still match.
    pub logical_text: Option<String>,
    pub inline_bg: Option<[u8; 4]>,
    /// True when CSS collapsible whitespace or an explicit `<br>` separated this
    /// run from the preceding inline item in source order (false for unspaced
    /// CJK/Thai/inline splits).
    pub space_before: bool,
    /// True when `::first-line` or `::first-letter` altered this run's effective
    /// style during layout so paint-only updates will not clobber it with the
    /// originating element's base style.
    pub has_typographic_pseudo: bool,
    /// True for vertical writing-mode runs: `rect.width` is the column
    /// thickness and `rect.height` is the downward inline extent.
    pub vertical: bool,
    /// For vertical runs, true when the glyphs are rotated 90° clockwise
    /// (sideways text) and false when each cluster is drawn upright.
    pub vertical_rotated: bool,
    /// True for `sideways-lr` rotated runs, which turn 90° counterclockwise.
    pub vertical_ccw: bool,
}

impl TextRun {
    #[inline]
    pub fn search_text(&self) -> &str {
        self.logical_text.as_deref().unwrap_or(&self.text)
    }
}

/// Identifies the originating DOM element of a generated `::before` or `::after`
/// anonymous `LayoutNode` so paint-only animations (e.g., skeleton shimmers) can
/// update the pseudo-element box in place without rebuilding the layout tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PseudoOrigin {
    Before(NodeId),
    After(NodeId),
}

impl PseudoOrigin {
    #[inline]
    pub const fn owner(self) -> NodeId {
        match self {
            Self::Before(id) | Self::After(id) => id,
        }
    }
}

/// Slot context a block box was laid out under. Incremental layout reuses
/// the previous box only when every field matches the new slot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ReuseCtx {
    pub slot_w_bits: u32,
    pub containing_w_bits: u32,
    pub cb_h_bits: u32,
    pub cb_h_definite: bool,
    pub ordinal: u32,
    /// The box was laid out when no enclosing/sibling float overlapped its
    /// slot. Reuse is refused once the float environment changes, because
    /// line boxes and BFC narrowing keep the old float geometry otherwise.
    pub floats_clear: bool,
    /// Legacy `-webkit-center` block-table centering state.
    pub centered: bool,
}

#[derive(Debug, Clone, Default)]
pub struct LayoutNode {
    pub dom_node: Option<NodeId>,
    pub pseudo_origin: Option<PseudoOrigin>,
    pub style: ComputedStyle,
    pub dims: Dimensions,
    /// Laid-out children. Crate-private: structural edits reallocate this
    /// buffer, which would invalidate the `PlacementCache` node pointers of
    /// the owning `LayoutTree`; layout code pairs every such edit with
    /// `invalidate_placements`. External readers use [`LayoutNode::children`].
    pub(crate) children: Vec<LayoutNode>,
    pub text_runs: Vec<TextRun>,
    pub list_marker: Option<(f32, f32, String)>,
    pub is_fixed: bool,
    /// Bounding box of all `text_runs` owned directly by this node, in page CSS px.
    /// Used for O(1) viewport culling of `Phase::Text` steps before pushing clips.
    pub(crate) text_bounds: Option<Rect>,
    /// Last in-flow line baseline relative to the content top. The
    /// offset stays valid when this subtree is moved into an outer line.
    pub(crate) last_baseline: Option<f32>,
    pub(crate) natural_height: Option<f32>,
    /// End of the laid-out tracks relative to the content origin, including
    /// empty tracks. Relative offsets survive subtree translation.
    pub(crate) grid_extent: [f32; 2],
    /// CSS 2.1 §8.3.1: the box has zero height and no border/padding/content,
    /// so its top and bottom margins collapse through it.
    pub(crate) self_collapsing: bool,
    /// Border/content rectangles of inline descendants that have no
    /// `LayoutNode` of their own, relative to this box's content origin.
    pub(crate) inline_boxes: Vec<(NodeId, Rect)>,
    /// Flex and grid items establish a block formatting context even when
    /// their computed `overflow` is visible (CSS Flexbox §4 / Grid §6).
    pub(crate) bfc_item: bool,
    /// Incremental layout: slot context of the last layout of this box plus
    /// the DOM subtree stamp seen at that time. `None` for boxes that were
    /// laid out outside the reuse-eligible block-child path (flex/grid/table
    /// items, anonymous and pseudo boxes keep `None` only when laid out in
    /// contexts this crate does not consider reusable).
    pub(crate) reuse: Option<ReuseCtx>,
    pub(crate) reuse_stamp: u64,
    /// (relative + inherited inline) visual offset applied by
    /// `place_visual_box`. Placement walks subtract it before applying a new
    /// offset so repeated passes over reused subtrees stay idempotent.
    pub(crate) applied_offset: (f32, f32),
    /// Transform translate already applied by `apply_transform_offset`.
    pub(crate) applied_transform: (f32, f32),
    /// The subtree contains out-of-flow descendants placed against a
    /// containing block that may live outside the subtree. Incremental
    /// layout refuses to wholesale-reuse such boxes (their absolute/fixed
    /// descendants must be re-placed after structural changes).
    pub(crate) has_oof: bool,
    /// The subtree contains floated descendants. Their placement interacts
    /// with ancestor float state through physical positions, so incremental
    /// reuse refuses such subtrees.
    pub(crate) has_float: bool,
    /// The subtree contains `display: list-item` descendants: their markers
    /// depend on list ordinals of siblings outside the subtree, which reuse
    /// cannot re-derive.
    pub(crate) has_list_item: bool,
    /// The subtree contains a flattened relative-positioned inline ancestor
    /// whose offset is applied to text runs during placement. Re-running
    /// placement on a reused subtree would apply that offset twice.
    pub(crate) has_inline_relative: bool,
    /// Layout epoch in which this box was last laid out from scratch (not
    /// wholesale-reused). Used by the incremental CSSOM capture path.
    pub(crate) fresh_epoch: u64,
    /// Layout epoch in which this box was translated, including reused
    /// subtrees moved by a fresh ancestor. Delta capture refreshes their
    /// bounds without falling back to a full-tree copy.
    pub(crate) moved_epoch: u64,
}

impl LayoutNode {
    /// Read-only view of the laid-out children (see the field docs).
    pub fn children(&self) -> &[LayoutNode] {
        &self.children
    }

    /// True when this box was laid out from scratch in `epoch` (its subtree
    /// was not wholesale-reused from the previous pass).
    pub fn laid_out_in_epoch(&self, epoch: u64) -> bool {
        self.fresh_epoch == epoch
    }

    /// True when this box was laid out from scratch after `base_epoch`, the
    /// epoch of the snapshot a delta capture starts from. Chained incremental
    /// passes advance the epoch several times before a capture; a box laid
    /// out in any intermediate pass is newer than that snapshot.
    pub fn laid_out_after(&self, base_epoch: u64) -> bool {
        self.fresh_epoch > base_epoch
    }

    /// Appends a child. Only usable on detached trees: outside the crate no
    /// `&mut` to a plan-connected node is reachable (the root and the
    /// children field are crate-private), and in-crate layout code pairs
    /// structural edits with `invalidate_placements`.
    pub fn add_child(&mut self, child: LayoutNode) {
        self.children.push(child);
    }

    pub fn new(dom_node: Option<NodeId>, style: ComputedStyle) -> Self {
        let is_fixed = style.position == ferrum_css::Position::Fixed;
        Self {
            dom_node,
            pseudo_origin: None,
            style,
            dims: Dimensions::default(),
            children: Vec::new(),
            text_runs: Vec::new(),
            list_marker: None,
            is_fixed,
            text_bounds: None,
            last_baseline: None,
            natural_height: None,
            grid_extent: [0.; 2],
            self_collapsing: false,
            inline_boxes: Vec::new(),
            bfc_item: false,
            reuse: None,
            reuse_stamp: 0,
            applied_offset: (0., 0.),
            applied_transform: (0., 0.),
            has_oof: false,
            has_float: false,
            has_list_item: false,
            has_inline_relative: false,
            fresh_epoch: 0,
            moved_epoch: 0,
        }
    }

    /// CSS Grid §5.3. The grid itself contributes to scrollable overflow,
    /// including trailing padding when the grid is a scroll container.
    pub fn grid_overflow_end(&self) -> Option<(f32, f32)> {
        use ferrum_css::Display;
        if !matches!(self.style.display, Display::Grid | Display::InlineGrid) {
            return None;
        }
        let scroll = self.style.overflow_hidden || self.style.overflow_y_scrollable;
        let [w, h] = self.grid_extent;
        let (content, pad) = (self.dims.content, self.dims.padding);
        Some((
            content.x + w + if scroll { pad.right } else { 0. },
            content.y + h + if scroll { pad.bottom } else { 0. },
        ))
    }

    /// CSSOM and native scroll gestures use the same padding-box origin.
    /// The caller supplies each child's propagated overflow, either while
    /// walking the whole document or just the visible scroll subtree.
    pub fn scroll_content_extent(&self, mut child_extent: impl FnMut(&Self) -> ScrollExtent) -> ScrollExtent {
        use ferrum_css::{Position, style::Overflow};
        let client = self.dims.padding_box();
        let mut left = client.x;
        let mut top = client.y;
        let mut right = client.right();
        let mut bottom = client.bottom();
        let inline_rtl = self.style.writing_mode.is_vertical()
            && (self.style.direction_rtl
                ^ matches!(self.style.writing_mode, ferrum_css::WritingMode::SidewaysLr));
        let trailing = self.style.overflow_hidden
            && matches!(self.style.overflow_x, Overflow::Auto | Overflow::Scroll | Overflow::Hidden);
        let trailing_y = self.style.overflow_hidden
            && matches!(self.style.overflow_y, Overflow::Auto | Overflow::Scroll | Overflow::Hidden);
        let left_pad = if trailing { self.dims.padding.left } else { 0. };
        let right_pad = if trailing { self.dims.padding.right } else { 0. };
        let top_pad = if trailing_y && inline_rtl { self.dims.padding.top } else { 0. };
        if let Some((x, y)) = self.grid_overflow_end() {
            if self.style.writing_mode.block_rtl() {
                let [w, _] = self.grid_extent;
                left = left.min(self.dims.content.right() - w - left_pad);
            } else {
                right = right.max(x);
            }
            if inline_rtl {
                let [_, h] = self.grid_extent;
                top = top.min(self.dims.content.bottom() - h - top_pad);
            } else {
                bottom = bottom.max(y);
            }
        }
        for run in &self.text_runs {
            left = left.min(run.rect.x - left_pad);
            top = top.min(run.rect.y - top_pad);
            right = right.max(run.rect.right() + right_pad);
            bottom = bottom.max(run.rect.bottom());
        }
        for child in &self.children {
            let extent = child_extent(child);
            if child.is_fixed {
                continue;
            }
            left = left.min(extent.left);
            top = top.min(extent.top);
            right = right.max(extent.right);
            bottom = bottom.max(extent.bottom);
            // An absolute inset:0 overlay already covers the padding box.
            // Only in-flow items need trailing space beyond their own edge.
            if (left_pad > 0. || right_pad > 0.) && child.style.position != Position::Absolute {
                let border = child.dims.border_box();
                left = left.min(border.x - left_pad);
                right = right.max(border.right() + right_pad);
            }
            if top_pad > 0. && child.style.position != Position::Absolute {
                top = top.min(child.dims.border_box().y - top_pad);
            }
        }
        ScrollExtent { left, top, right, bottom }
    }

    pub(crate) fn overlay_scrollbars(&self, (x, y): (f32, f32)) -> (bool, bool) {
        let (horizontal, vertical) = self.style.scrollbar_axes();
        (horizontal && x.abs() > 4., vertical && y.abs() > 4.)
    }

    /// Signed distance from the initial origin. Reversed flex rows also
    /// overflow toward the left. Never invent a range on an empty side.
    pub fn horizontal_scroll_limit(&self, extent: ScrollExtent) -> f32 {
        use ferrum_css::{Display, FlexDirection};
        let client = self.dims.padding_box();
        let reverse = matches!(self.style.display, Display::Flex | Display::InlineFlex)
            && self.style.flex_direction == FlexDirection::RowReverse;
        let rtl_x = if self.style.writing_mode.is_vertical() {
            self.style.writing_mode.block_rtl()
        } else {
            self.style.direction_rtl
        };
        if rtl_x ^ reverse && extent.left < client.x - 0.01 {
            extent.left - client.x
        } else {
            (extent.right - client.right()).max(0.)
        }
    }

    /// Signed vertical scroll limit from the initial origin. Vertical writing
    /// modes whose inline axis runs bottom-to-top overflow upward (negative).
    pub fn vertical_scroll_limit(&self, extent: ScrollExtent) -> f32 {
        let client = self.dims.padding_box();
        let reverse_y = self.style.writing_mode.is_vertical()
            && (self.style.direction_rtl
                ^ matches!(self.style.writing_mode, ferrum_css::WritingMode::SidewaysLr));
        if reverse_y && extent.top < client.y - 0.01 {
            extent.top - client.y
        } else {
            (extent.bottom - client.bottom()).max(0.)
        }
    }

    /// Each child contributes its border box to the parent. Only the
    /// unmasked axes can contribute overflow outside that border.
    pub fn propagated_scroll_extent(&self, extent: ScrollExtent) -> ScrollExtent {
        use ferrum_css::style::Overflow;
        let border = self.dims.border_box();
        let clip_x = self.style.overflow_hidden && self.style.overflow_x != Overflow::Visible;
        let clip_y = self.style.overflow_hidden && self.style.overflow_y != Overflow::Visible;
        ScrollExtent {
            left: if clip_x { border.x } else { extent.left.min(border.x) },
            top: if clip_y { border.y } else { extent.top.min(border.y) },
            right: if clip_x { border.right() } else { extent.right.max(border.right()) },
            bottom: if clip_y { border.bottom() } else { extent.bottom.max(border.bottom()) },
        }
    }

    /// Conservative page-coordinate bounding box of this node's outside list marker,
    /// if any. Covers glyph ascenders, descenders, and horizontal extent for any
    /// font size and marker string length.
    pub(crate) fn list_marker_rect(&self) -> Option<Rect> {
        let (mx, my, _) = self.list_marker.as_ref()?;
        let fs = self.style.font_size.max(2.0);
        let bb = self.dims.border_box();
        // `attach_list_marker` places `mx = border_box.x - mw - 7.0` and `my = baseline_y`.
        let pad_x = fs * 0.25 + 4.0;
        let x0 = *mx - pad_x;
        let x1 = bb.x.max(*mx + fs) + 4.0;
        let y0 = *my - fs * 1.4 - 4.0;
        let y1 = *my + fs * 0.6 + 4.0;
        Some(Rect {
            x: x0,
            y: y0,
            width: (x1 - x0).max(0.0),
            height: (y1 - y0).max(0.0),
        })
    }

    pub fn translate_subtree(&mut self, dx: f32, dy: f32) {
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        self.moved_epoch = active_layout_epoch();
        self.dims.translate(dx, dy);
        if let Some(m) = &mut self.list_marker {
            m.0 += dx;
            m.1 += dy;
        }
        for r in &mut self.text_runs {
            r.rect.x += dx;
            r.rect.y += dy;
            r.baseline_y += dy;
        }
        if let Some(tb) = &mut self.text_bounds {
            tb.x += dx;
            tb.y += dy;
        }
        for c in &mut self.children {
            // `position: fixed` descendants are anchored to the viewport (unless the parent
            // itself establishes a transformed containing block).
            if c.is_fixed {
                continue;
            }
            c.translate_subtree(dx, dy);
        }
    }
}

#[derive(Debug, Clone)]
pub struct SearchMatch {
    pub rect: Rect,
    pub continuation: Vec<Rect>,
    pub containers: Vec<NodeId>,
    pub is_fixed: bool,
}

/// Inputs of the last layout pass of a tree. An incremental update runs
/// only when every input matches the stored fingerprint; any difference
/// forces a full rebuild (conservative by design).
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutFingerprint {
    pub viewport_w_bits: u64,
    pub viewport_h_bits: u64,
    pub doc_epoch: u64,
    pub fonts_epoch: u64,
    pub images_revision: u64,
    pub media_generation: u64,
    /// `Rc::as_ptr` values of the author stylesheet set, in document order.
    pub sheets: Vec<usize>,
    pub interaction: ferrum_css::InteractionState,
    /// Media state feeds the cascade without touching the DOM (no subtree
    /// stamps), so any flip forces a full rebuild.
    pub dark_mode: bool,
    pub reduced_motion: bool,
    /// Sampled CSS/JS animations can change styles between passes.
    pub animations_active: bool,
    /// Container queries or `ch` sizing feed layout results back into the
    /// cascade, which plain stamp checks cannot observe.
    pub style_feedback: bool,
    /// Callers that maintain aggregate style flags (`StyleCache`) set this to
    /// true so `plan_update` does not re-scan every computed style.
    pub style_checks_cached: bool,
    pub has_ch_dimensions: bool,
    pub has_inline_relative_ruby: bool,
    pub has_float: bool,
}

impl LayoutFingerprint {
    /// Layout-environment inputs (animation/style-feedback flags excluded):
    /// equal values mean an unchanged geometry can reuse the retained tree
    /// when all computed-style differences are paint-only.
    pub fn same_layout_inputs(&self, other: &Self) -> bool {
        self.viewport_w_bits == other.viewport_w_bits
            && self.viewport_h_bits == other.viewport_h_bits
            && self.doc_epoch == other.doc_epoch
            && self.fonts_epoch == other.fonts_epoch
            && self.images_revision == other.images_revision
            && self.media_generation == other.media_generation
            && self.sheets == other.sheets
            && self.interaction == other.interaction
            && self.dark_mode == other.dark_mode
            && self.reduced_motion == other.reduced_motion
    }
}

#[derive(Debug, Clone)]
pub struct LayoutTree {
    /// Crate-private: the root is an inline field, so moving the tree moves
    /// it; direct structural edits from outside would invalidate the
    /// `PlacementCache` node pointers without the paired re-plan.
    pub(crate) root: LayoutNode,
    pub(crate) plan: Vec<crate::stacking::Step>,
    pub(crate) static_nodes: Vec<crate::stacking::StaticNode>,
    pub(crate) dom_to_index: HashMap<NodeId, usize>,
    pub(crate) modal_dialogs: Vec<NodeId>,
    pub(crate) placement_cache: std::cell::RefCell<crate::stacking::PlacementCache>,
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub content_height: f32,
    pub node_bounds: HashMap<NodeId, Rect>,
    pub(crate) has_typographic_pseudo_runs: bool,
    /// Inputs of the most recent pass (build or update). `None` when the
    /// caller did not record them; incremental updates then refuse to run.
    pub fingerprint: Option<LayoutFingerprint>,
    /// DOM nodes and inline fragment ids whose boxes were dropped during the
    /// most recent incremental update (removed children, hidden fragments).
    /// Empty after a full build.
    pub pruned_dom_ids: Vec<NodeId>,
    /// Monotonic identity of this tree's layout pass. Incremental updates
    /// advance it; a full build starts at 1.
    pub(crate) epoch: u64,
    /// Epoch of the snapshot the current delta chain started from (`None`
    /// after a full build or after the chain was acknowledged/rebuilt). A
    /// CSSOM snapshot captured from exactly `capture_delta_base` may be
    /// patched incrementally instead of rebuilt; chained passes keep the
    /// original base while advancing `epoch`.
    pub(crate) capture_delta_base: Option<u64>,
    /// True when a full rebuild produced the tree or a chained incremental
    /// pass inherited a full-bounds fallback, so node bounds need a full copy.
    pub(crate) capture_bounds_full: bool,
    /// DOM ids owned by freshly laid out boxes (including inline fragments)
    /// and moved reused subtrees whose `node_bounds` entries must be refreshed
    /// on a delta capture.
    pub(crate) capture_updated: Vec<NodeId>,
    /// Epoch of this tree acknowledged by the owning CSSOM snapshot
    /// (`View::capture`). Chained incremental updates without an intervening
    /// capture inherit one delta base; an acknowledged tree starts the next
    /// update from its own epoch.
    pub(crate) capture_ack_epoch: Cell<Option<u64>>,
    /// Lazily built per-band paint candidate index, cleared whenever
    /// tree structure, geometry, stacking or band classification changes.
    /// Pure paint-only style patches keep it: step indices, y ranges and
    /// simplicity flags stay valid while paint reads the fresh node styles.
    pub(crate) paint_bands: std::cell::RefCell<Option<crate::stacking::PaintBandCache>>,
}

impl LayoutTree {
    /// Layout pass identity of this tree.
    pub fn epoch(&self) -> u64 { self.epoch }
    pub fn capture_delta_base(&self) -> Option<u64> { self.capture_delta_base }
    pub fn capture_bounds_full(&self) -> bool { self.capture_bounds_full }
    pub fn capture_updated(&self) -> &[NodeId] { &self.capture_updated }
    /// Marks this tree epoch as captured by the owning CSSOM snapshot.
    /// Chained incremental updates then start a fresh delta base.
    pub fn mark_captured(&self) { self.capture_ack_epoch.set(Some(self.epoch)); }
    /// True when this epoch was already captured by its owning `View`.
    pub(crate) fn capture_acknowledged(&self) -> bool {
        self.capture_ack_epoch.get() == Some(self.epoch)
    }

    /// Query size is physical content-box geometry in CSS pixels. Never
    /// measure a transformed rect, borders, or scrolling overflow here.
    pub fn container_sizes(&self) -> ferrum_css::container::Sizes {
        use ferrum_css::{ContainerType, Display};
        let mut sizes = HashMap::new();
        let mut pending = vec![&self.root];
        while let Some(node) = pending.pop() {
            if let Some(id) = node.dom_node
                && node.style.container_type != ContainerType::Normal
                && !matches!(
                    node.style.display,
                    Display::Inline
                        | Display::Contents
                        | Display::None
                        | Display::InlineListItem
                        | Display::Ruby
                        | Display::RubyBase
                        | Display::RubyText
                )
            {
                let r = node.dims.content;
                let height = if node.style.container_type == ContainerType::Size { r.height } else { 0. };
                sizes.insert(id, (r.width.max(0.), height.max(0.)));
            }
            pending.extend(&node.children);
        }
        sizes
    }

    /// Extracts selected text and visual highlight rectangles between two page-space points
    /// `(start_x, start_y)` and `(end_x, end_y)` for drag-selection and `Ctrl+C` copy.
    pub fn extract_selected_text(&self, p0: (f32, f32), p1: (f32, f32)) -> (String, Vec<Rect>) {
        let (start, end) = if p0.1 < p1.1 || (p0.1 == p1.1 && p0.0 <= p1.0) {
            (p0, p1)
        } else {
            (p1, p0)
        };
        let mut runs: Vec<(usize, bool, f32, f32, Rect, &str, bool)> = Vec::new();
        let mut block_seq = 0usize;
        Self::collect_all_text_runs(&self.root, &mut block_seq, &mut runs);

        let mut text = String::new();
        let mut rects = Vec::new();
        let mut prev: Option<(usize, f32)> = None;

        for (block_id, block_rtl, ry, rx, r, content, space_before) in runs {
            let line_mid_y = ry + r.height * 0.5;
            if line_mid_y < start.1 - r.height * 0.4 || line_mid_y > end.1 + r.height * 0.4 {
                continue;
            }
            let same_start_line = start.1 >= ry - 0.01 && start.1 < ry + r.height;
            let same_end_line = end.1 >= ry && end.1 <= ry + r.height + 0.01;

            if same_start_line && same_end_line {
                let lo_x = start.0.min(end.0);
                let hi_x = start.0.max(end.0);
                if rx + r.width < lo_x || rx > hi_x {
                    continue;
                }
            } else {
                if same_start_line {
                    if block_rtl {
                        if rx > start.0 {
                            continue;
                        }
                    } else if rx + r.width < start.0 {
                        continue;
                    }
                }
                if same_end_line {
                    if block_rtl {
                        if rx + r.width < end.0 {
                            continue;
                        }
                    } else if rx > end.0 {
                        continue;
                    }
                }
            }

            if let Some((prev_block, py)) = prev {
                if (ry - py).abs() > r.height * 0.6 {
                    if block_id != prev_block || space_before {
                        text.push('\n');
                    }
                } else if block_id != prev_block || space_before {
                    text.push(' ');
                }
            }
            prev = Some((block_id, ry));
            text.push_str(content);
            rects.push(r);
        }

        (text, rects)
    }

    fn collect_all_text_runs<'a>(
        ln: &'a LayoutNode,
        block_seq: &mut usize,
        out: &mut Vec<(usize, bool, f32, f32, Rect, &'a str, bool)>,
    ) {
        let block_id = *block_seq;
        *block_seq += 1;
        let block_rtl = ln.style.direction_rtl;
        for run in &ln.text_runs {
            out.push((
                block_id,
                block_rtl,
                run.rect.y,
                run.rect.x,
                run.rect,
                run.search_text(),
                run.space_before,
            ));
        }
        for c in &ln.children {
            Self::collect_all_text_runs(c, block_seq, out);
        }
    }
}
