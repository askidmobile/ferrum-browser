//! Find in page searches a single visible text stream per block. The layout
//! engine splits words and inline styles into separate paint runs.
use crate::{LayoutNode, LayoutTree, Rect, SearchMatch, TextRun};
use ferrum_html::NodeId;

const MAX_MATCHES: usize = 25_000;

struct Chunk<'a> {
    run: &'a TextRun,
    rtl: bool,
    start: usize,
    end: usize,
    chars: usize,
    scanned: usize,
    column: usize,
}
impl Chunk<'_> {
    /// Matches are visited in order. Do not re-scan a long line for every hit.
    fn x_at(&mut self, stream: &str, position: usize) -> f32 {
        let at = position.clamp(self.start, self.end);
        self.column += stream[self.scanned..at].chars().count();
        self.scanned = at;
        let frac = self.column as f32 / self.chars.max(1) as f32;
        if self.rtl {
            self.run.rect.x + self.run.rect.width * (1.0 - frac)
        } else {
            self.run.rect.x + self.run.rect.width * frac
        }
    }
}
fn run_is_rtl(run: &TextRun) -> bool {
    if run.style.unicode_bidi.is_override() {
        return run.style.direction_rtl;
    }
    let mut saw_digit = false;
    for ch in run.search_text().chars() {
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
            return true;
        }
        if ch.is_alphabetic() {
            return false;
        }
    }
    if saw_digit {
        return false;
    }
    run.style.direction_rtl
}
fn append_space(s: &mut String) {
    if !s.is_empty() && !s.ends_with(' ') {
        s.push(' ')
    }
}
fn normalize(s: &mut String, word: &str) {
    for ch in word.chars() {
        if ch.is_whitespace() {
            append_space(s)
        } else {
            s.extend(ch.to_lowercase())
        }
    }
}
fn collect(
    node: &LayoutNode,
    q: &str,
    fixed: bool,
    parents: &mut Vec<NodeId>,
    out: &mut Vec<SearchMatch>,
) {
    if out.len() >= MAX_MATCHES || node.style.visibility_hidden {
        return;
    }
    let fixed = fixed || node.is_fixed;
    let scroller = node.dom_node.filter(|_| node.style.overflow_y_scrollable);
    if let Some(id) = scroller {
        parents.push(id)
    }
    if !node.text_runs.is_empty() {
        let mut stream = String::new();
        let mut chunks: Vec<Chunk> = Vec::new();
        for run in &node.text_runs {
            let search_txt = run.search_text();
            if run.style.visibility_hidden || search_txt.is_empty() {
                continue;
            }
            if !chunks.is_empty() && run.space_before {
                append_space(&mut stream);
            }
            let start = stream.len();
            normalize(&mut stream, search_txt);
            let end = stream.len();
            if start != end {
                let chars = stream[start..end].chars().count();
                chunks.push(Chunk {
                    run,
                    rtl: run_is_rtl(run),
                    start,
                    end,
                    chars,
                    scanned: start,
                    column: 0,
                });
            }
        }
        let mut next = 0;
        for (start, _) in stream.match_indices(q) {
            if out.len() >= MAX_MATCHES {
                break;
            }
            let end = start + q.len();
            while next < chunks.len() && chunks[next].end <= start {
                next += 1;
            }
            let mut parts: Vec<Rect> = Vec::new();
            for ch in &mut chunks[next..] {
                if ch.start >= end {
                    break;
                }
                let a = ch.x_at(&stream, start);
                let b = ch.x_at(&stream, end);
                let (x, right) = (a.min(b), a.max(b));
                let r = ch.run.rect;
                let gap_limit = ch.run.style.font_size * 0.65;
                if let Some(prev) = parts.last_mut()
                    && (prev.y - r.y).abs() < 0.5
                    && x <= prev.x + prev.width + gap_limit
                    && right >= prev.x - gap_limit
                {
                    let left = prev.x.min(x);
                    let far_right = (prev.x + prev.width).max(right);
                    prev.x = left;
                    prev.width = (far_right - left).max(2.);
                    prev.height = prev.height.max(r.height);
                } else {
                    parts.push(Rect {
                        x,
                        y: r.y,
                        width: (right - x).max(2.),
                        height: r.height,
                    });
                }
            }
            let mut parts = parts.into_iter();
            if let Some(rect) = parts.next() {
                out.push(SearchMatch {
                    rect,
                    continuation: parts.collect(),
                    is_fixed: fixed,
                    containers: parents.clone(),
                });
            }
        }
    }
    for child in &node.children {
        collect(child, q, fixed, parents, out);
    }
    if scroller.is_some() {
        parents.pop();
    }
}

impl LayoutTree {
    pub fn find_text_matches(&self, query: &str) -> Vec<SearchMatch> {
        let mut q = String::new();
        normalize(&mut q, query.trim());
        let mut out = Vec::new();
        if !q.is_empty() {
            collect(&self.root, &q, false, &mut Vec::new(), &mut out);
            out.sort_by(|a, b| {
                a.rect
                    .y
                    .total_cmp(&b.rect.y)
                    .then(a.rect.x.total_cmp(&b.rect.x))
            });
        }
        out
    }
}
