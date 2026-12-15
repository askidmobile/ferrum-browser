//! Find in page searches a single visible text stream per block. The layout
//! engine splits words and inline styles into separate paint runs.
use crate::{LayoutNode, LayoutTree, Rect, SearchMatch, TextRun};
use ferrum_html::NodeId;

const MAX_MATCHES: usize = 25_000;

struct Chunk<'a> {
    run: &'a TextRun,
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
        self.run.rect.x + self.run.rect.width * self.column as f32 / self.chars.max(1) as f32
    }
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
            if run.style.visibility_hidden || run.text.is_empty() {
                continue;
            }
            if let Some(last) = chunks.last() {
                let r = last.run.rect;
                if (r.y - run.rect.y).abs() > 0.5 || run.rect.x - r.x - r.width > 0.5 {
                    append_space(&mut stream);
                }
            }
            let start = stream.len();
            normalize(&mut stream, &run.text);
            let end = stream.len();
            if start != end {
                let chars = stream[start..end].chars().count();
                chunks.push(Chunk {
                    run,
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
                let x = ch.x_at(&stream, start);
                let right = ch.x_at(&stream, end);
                let r = ch.run.rect;
                if let Some(prev) = parts.last_mut()
                    && (prev.y - r.y).abs() < 0.5
                    && x >= prev.x
                {
                    prev.width = (right - prev.x).max(prev.width);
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
