//! CSS Box Model geometry, LayoutNode tree, and inline text run definitions.

use ferrum_css::ComputedStyle;
use ferrum_html::NodeId;
use std::collections::HashMap;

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
}

impl Dimensions {
    pub fn padding_box(&self) -> Rect {
        self.content.expand(self.padding)
    }

    pub fn border_box(&self) -> Rect {
        self.padding_box().expand(self.border)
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
    pub inline_bg: Option<[u8; 4]>,
}

#[derive(Debug, Clone)]
pub struct LayoutNode {
    pub dom_node: Option<NodeId>,
    pub style: ComputedStyle,
    pub dims: Dimensions,
    pub children: Vec<LayoutNode>,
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
    /// Flex and grid items establish a block formatting context even when
    /// their computed `overflow` is visible (CSS Flexbox §4 / Grid §6).
    pub(crate) bfc_item: bool,
}

impl LayoutNode {
    pub fn new(dom_node: Option<NodeId>, style: ComputedStyle) -> Self {
        let is_fixed = style.position == ferrum_css::Position::Fixed;
        Self {
            dom_node,
            style,
            dims: Dimensions::default(),
            children: Vec::new(),
            text_runs: Vec::new(),
            list_marker: None,
            is_fixed,
            text_bounds: None,
            last_baseline: None,
            natural_height: None,
            bfc_item: false,
        }
    }

    pub fn translate_subtree(&mut self, dx: f32, dy: f32) {
        if dx == 0.0 && dy == 0.0 {
            return;
        }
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

#[derive(Debug, Clone)]
pub struct LayoutTree {
    pub root: LayoutNode,
    pub(crate) plan: Vec<crate::stacking::Step>,
    pub(crate) static_nodes: Vec<crate::stacking::StaticNode>,
    pub(crate) dom_to_index: HashMap<NodeId, usize>,
    pub(crate) modal_dialogs: Vec<NodeId>,
    pub(crate) placement_cache: std::cell::RefCell<crate::stacking::PlacementCache>,
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub content_height: f32,
    pub node_bounds: HashMap<NodeId, Rect>,
}

impl LayoutTree {
    /// Query size is physical content-box geometry in CSS pixels. Never
    /// measure a transformed rect, borders, or scrolling overflow here.
    pub fn container_sizes(&self) -> ferrum_css::container::Sizes {
        use ferrum_css::{ContainerType, Display};
        let mut sizes = HashMap::new();
        let mut pending = vec![&self.root];
        while let Some(node) = pending.pop() {
            if let Some(id) = node.dom_node
                && node.style.container_type != ContainerType::Normal
                && !matches!(node.style.display, Display::Inline | Display::Contents | Display::None)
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
        let (start, end) = if p0.1 < p1.1 - 6.0 || ((p0.1 - p1.1).abs() <= 6.0 && p0.0 <= p1.0) {
            (p0, p1)
        } else {
            (p1, p0)
        };
        let mut runs: Vec<(f32, f32, Rect, &str)> = Vec::new();
        Self::collect_all_text_runs(&self.root, &mut runs);

        let mut text = String::new();
        let mut rects = Vec::new();
        let mut prev_y: Option<f32> = None;

        for (ry, rx, r, content) in runs {
            let line_mid_y = ry + r.height * 0.5;
            if line_mid_y < start.1 - r.height * 0.4 || line_mid_y > end.1 + r.height * 0.4 {
                continue;
            }
            let same_start_line = (line_mid_y - start.1).abs() <= r.height * 0.7;
            let same_end_line = (line_mid_y - end.1).abs() <= r.height * 0.7;

            if same_start_line && rx + r.width < start.0 {
                continue;
            }
            if same_end_line && rx > end.0 {
                continue;
            }

            if let Some(py) = prev_y {
                if (ry - py).abs() > r.height * 0.6 {
                    text.push('\n');
                } else {
                    text.push(' ');
                }
            }
            prev_y = Some(ry);
            text.push_str(content);
            rects.push(r);
        }

        (text, rects)
    }

    fn collect_all_text_runs<'a>(ln: &'a LayoutNode, out: &mut Vec<(f32, f32, Rect, &'a str)>) {
        for run in &ln.text_runs {
            out.push((run.rect.y, run.rect.x, run.rect, run.text.as_str()));
        }
        for c in &ln.children {
            Self::collect_all_text_runs(c, out);
        }
    }
}
