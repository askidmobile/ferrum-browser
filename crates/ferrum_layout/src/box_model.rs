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

impl Rect {
    #[inline]
    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.width && py >= self.y && py <= self.y + self.height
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
    pub rel_dy: f32,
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
            rel_dy: 0.0,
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
        for c in &mut self.children {
            // `position: fixed` descendants are anchored to the viewport (unless the parent
            // itself establishes a transformed containing block).
            let parent_has_transform = !matches!(self.style.transform_tx, ferrum_css::LengthVal::Px(v) if v.abs() < 0.01)
                || !matches!(self.style.transform_ty, ferrum_css::LengthVal::Px(v) if v.abs() < 0.01);
            if c.is_fixed && !parent_has_transform {
                continue;
            }
            c.translate_subtree(dx, dy);
        }
    }
}

#[derive(Debug, Clone)]
pub struct SearchMatch {
    pub rect: Rect,
    pub is_fixed: bool,
}

#[derive(Debug, Clone)]
pub struct LayoutTree {
    pub root: LayoutNode,
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub content_height: f32,
    pub node_bounds: HashMap<NodeId, Rect>,
}

impl LayoutTree {
    /// Finds all visual bounding rectangles matching `query` case-insensitively (`Ctrl+F`).
    pub fn find_text_matches(&self, query: &str) -> Vec<SearchMatch> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        Self::collect_matches(&self.root, &q, false, &mut out);
        out
    }

    fn collect_matches(
        ln: &LayoutNode,
        q_lower: &str,
        in_fixed: bool,
        out: &mut Vec<SearchMatch>,
    ) {
        let fixed = in_fixed || ln.is_fixed;
        for run in &ln.text_runs {
            let low = run.text.to_lowercase();
            let total_chars = run.text.chars().count().max(1) as f32;
            let q_chars = q_lower.chars().count() as f32;
            let mut search_from = 0usize;
            while let Some(rel_byte) = low[search_from..].find(q_lower) {
                let abs_byte = search_from + rel_byte;
                let char_start = low[..abs_byte].chars().count() as f32;
                let x = run.rect.x + (char_start / total_chars) * run.rect.width;
                let w = ((q_chars / total_chars) * run.rect.width).max(6.0);
                out.push(SearchMatch {
                    rect: Rect {
                        x,
                        y: run.rect.y,
                        width: w,
                        height: run.rect.height,
                    },
                    is_fixed: fixed,
                });
                search_from = abs_byte + q_lower.len().max(1);
            }
        }
        for c in &ln.children {
            Self::collect_matches(c, q_lower, fixed, out);
        }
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
