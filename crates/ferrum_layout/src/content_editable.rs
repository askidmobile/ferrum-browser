//! Hit-testing and caret geometry for `contenteditable` editing hosts.

use crate::{LayoutNode, LayoutTree, Rect, TextRun};
use ferrum_css::{ComputedStyle, TextTransform};
use ferrum_html::{Document, NodeId, NodeKind};
use ferrum_render::FontSystem;
use ferrum_render::text::grapheme_boundaries;
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

/// Counts host text-run index constructions in tests so a single Up/Down key
/// press can be asserted to walk the host layout subtree once.
#[cfg(test)]
static HOST_RUN_INDEX_BUILDS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
static CONTEXT_BUILDS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// UTF-8 boundary at or before `index`.
fn floor_char_boundary(text: &str, index: usize) -> usize {
    let mut i = index.min(text.len());
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn is_collapsible_ws(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0C')
}

/// Case folding used to align layout text (already `text-transform`ed) with
/// the untransformed DOM text.
fn folded_for_match(text: &str, tt: TextTransform) -> String {
    match tt {
        TextTransform::Uppercase => text.to_uppercase(),
        TextTransform::Lowercase | TextTransform::Capitalize | TextTransform::None => {
            text.to_lowercase()
        }
    }
}

/// Aligns `run` (layout text after `text-transform` and whitespace collapsing)
/// with `dom` (raw text of the same DOM Text node), starting at `from`.
///
/// Returns `(pairs, first_dom)` where `pairs` maps run byte boundaries to DOM
/// byte boundaries and `first_dom` is the DOM byte of the first matched
/// character (`from` when nothing matched). Every DOM offset in `pairs` is a
/// UTF-8 character boundary.
fn align_run_to_dom(
    run: &str,
    dom: &str,
    from: usize,
    tt: TextTransform,
) -> (Vec<(usize, usize)>, usize) {
    let from = floor_char_boundary(dom, from.min(dom.len()));
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    let mut first_dom: Option<usize> = None;
    let mut ri = 0usize;
    let mut di = from;
    while ri < run.len() {
        let Some(rc) = run[ri..].chars().next() else {
            break;
        };
        if is_collapsible_ws(rc) {
            let first_dc = dom[di..].chars().next();
            let dom_ws = first_dc.is_some_and(is_collapsible_ws);
            if first_dom.is_none() && dom_ws {
                first_dom = Some(di);
                pairs.push((ri, di));
            }
            ri += rc.len_utf8();
            if dom_ws {
                di += first_dc.map(char::len_utf8).unwrap_or(0);
            }
            if first_dom.is_some() {
                pairs.push((ri, di));
            }
            continue;
        }
        // Collapsed whitespace in the DOM is not part of the run text.
        while di < dom.len() {
            let Some(dc) = dom[di..].chars().next() else {
                break;
            };
            if !is_collapsible_ws(dc) {
                break;
            }
            di += dc.len_utf8();
        }
        let Some(dc) = dom[di..].chars().next() else {
            break;
        };
        // Fast path: unchanged text and ASCII case transforms need no folding.
        if rc == dc || rc.eq_ignore_ascii_case(&dc) {
            if first_dom.is_none() {
                first_dom = Some(di);
                pairs.push((0, di));
            }
            ri += rc.len_utf8();
            di += dc.len_utf8();
            pairs.push((ri, di));
            continue;
        }
        let dom_fold = folded_for_match(&dc.to_string(), tt);
        // One DOM character may expand into several layout characters
        // (`ß` -> `SS`, `İ` -> `i\u{307}`): consume the run prefix that folds
        // to the same DOM character.
        let mut consumed = String::new();
        let mut rj = ri;
        let mut matched = false;
        while rj < run.len() {
            let Some(ch) = run[rj..].chars().next() else {
                break;
            };
            consumed.push(ch);
            rj += ch.len_utf8();
            let run_fold = folded_for_match(&consumed, tt);
            if run_fold == dom_fold {
                matched = true;
                break;
            }
            if dom_fold.len() > run_fold.len() && dom_fold.starts_with(&run_fold) {
                continue;
            }
            break;
        }
        if !matched {
            break;
        }
        if first_dom.is_none() {
            first_dom = Some(di);
            pairs.push((0, di));
        }
        ri = rj;
        di += dc.len_utf8();
        pairs.push((ri, di));
    }
    (pairs, first_dom.unwrap_or(from))
}

fn map_align_offset(pairs: &[(usize, usize)], run_byte: usize, fallback: usize) -> usize {
    let mut dom = fallback;
    for &(r, d) in pairs {
        if r <= run_byte {
            dom = d;
        } else {
            break;
        }
    }
    dom
}

/// Maps a run string into the DOM text and returns the DOM byte window it
/// covers plus the alignment pairs. All offsets are clamped to UTF-8
/// boundaries.
fn align_run_window(
    logical: &str,
    dom_text: &str,
    cursor: usize,
    tt: TextTransform,
) -> (Vec<(usize, usize)>, usize, usize) {
    let cursor = floor_char_boundary(dom_text, cursor.min(dom_text.len()));
    let (pairs, first_dom) = align_run_to_dom(logical, dom_text, cursor, tt);
    let start_byte = floor_char_boundary(dom_text, first_dom.min(dom_text.len()));
    let end_byte = pairs
        .last()
        .map(|&(_, d)| floor_char_boundary(dom_text, d.min(dom_text.len())))
        .unwrap_or(start_byte)
        .max(start_byte);
    if end_byte > start_byte || logical.is_empty() {
        return (pairs, start_byte, end_byte);
    }
    // Fallback for runs the alignment cannot place (`::first-letter`
    // duplicates, bidi reordering): locate the literal substring.
    let found = dom_text
        .get(cursor..)
        .and_then(|rest| rest.find(logical))
        .map(|i| cursor + i)
        .or_else(|| dom_text.find(logical));
    if let Some(s) = found {
        let s = floor_char_boundary(dom_text, s);
        let e = floor_char_boundary(dom_text, (s + logical.len()).min(dom_text.len())).max(s);
        return (Vec::new(), s, e);
    }
    (pairs, start_byte, end_byte)
}

fn run_in_host(doc: &Document, node: NodeId, host: NodeId) -> bool {
    let mut cur = Some(node);
    for _ in 0..4096 {
        let Some(id) = cur else { return false };
        if id == host {
            return true;
        }
        cur = doc.nodes.get(id.0).and_then(|n| n.parent);
    }
    false
}

fn collect_host_runs<'a>(
    ln: &'a LayoutNode,
    doc: &Document,
    host: NodeId,
    out: &mut Vec<&'a TextRun>,
) {
    for run in &ln.text_runs {
        if run.style_node == NodeId(0) || run.style.visibility_hidden {
            continue;
        }
        if !matches!(
            doc.nodes.get(run.text_node.0).map(|n| &n.kind),
            Some(NodeKind::Text(_))
        ) {
            continue;
        }
        if run_in_host(doc, run.text_node, host) {
            out.push(run);
        }
    }
    for child in ln.children() {
        collect_host_runs(child, doc, host, out);
    }
}

/// Converts a UTF-16 offset into a UTF-8 byte boundary at or after it.
fn utf16_to_byte(text: &str, offset: usize) -> usize {
    let mut units = 0usize;
    for (byte, ch) in text.char_indices() {
        if units >= offset {
            return byte;
        }
        units += ch.len_utf16();
    }
    text.len()
}

/// Maps a byte offset in `run` (layout text, after `text-transform` and
/// whitespace collapsing) back to a UTF-8 boundary in `dom`.
fn map_run_byte_to_dom(run: &str, dom: &str, byte: usize, tt: TextTransform) -> usize {
    let byte = floor_char_boundary(run, byte.min(run.len()));
    if run == dom {
        return floor_char_boundary(dom, byte.min(dom.len()));
    }
    if let Some(pos) = dom.find(run) {
        let pos = floor_char_boundary(dom, pos);
        return floor_char_boundary(dom, (pos + byte).min(dom.len()));
    }
    let (pairs, first_dom) = align_run_to_dom(run, dom, 0, tt);
    floor_char_boundary(dom, map_align_offset(&pairs, byte, first_dom).min(dom.len()))
}

/// Maps a page-space point inside `host` to the nearest `(Text node, UTF-16 offset)`.
pub fn content_editable_offset(
    tree: &LayoutTree,
    fonts: &mut FontSystem,
    doc: &Document,
    host: NodeId,
    point: (f32, f32),
    zoom: f32,
) -> Option<(NodeId, usize)> {
    let mut runs = Vec::new();
    collect_host_runs(&tree.root, doc, host, &mut runs);
    if runs.is_empty() {
        return None;
    }
    let mut best: Option<(&TextRun, f32, f32)> = None;
    for run in runs {
        let r = run.rect;
        let dy = if point.1 < r.y {
            r.y - point.1
        } else if point.1 > r.y + r.height {
            point.1 - (r.y + r.height)
        } else {
            0.0
        };
        let dx = if point.0 < r.x {
            r.x - point.0
        } else if point.0 > r.x + r.width {
            point.0 - (r.x + r.width)
        } else {
            0.0
        };
        let score = dy * 8.0 + dx;
        if best.is_none_or(|(_, best_score, _)| score < best_score) {
            best = Some((run, score, point.0 - r.x));
        }
    }
    let (run, _, local_x) = best?;
    let text = run.text.as_str();
    let positions = fonts.styled_positions(text, &run.style, zoom);
    let mut best_col = 0usize;
    let mut best_dist = f32::INFINITY;
    for (col, x) in positions.iter().enumerate() {
        let dist = (local_x - *x).abs();
        if dist < best_dist {
            best_dist = dist;
            best_col = col;
        }
    }
    let mut run_byte = if best_col == 0 {
        0
    } else if best_col >= text.chars().count() {
        text.len()
    } else {
        text.char_indices()
            .nth(best_col)
            .map(|(b, _)| b)
            .unwrap_or(text.len())
    };
    if positions.len() <= best_col && best_col > 0 {
        run_byte = text.len();
    }
    let dom_text = match doc.nodes.get(run.text_node.0).map(|n| &n.kind) {
        Some(NodeKind::Text(t)) => t.as_str(),
        _ => text,
    };
    let (mapped_text, mapped_byte) = if let Some(logical) = run.logical_text.as_deref() {
        (logical, visual_byte_to_logical(logical, text, run_byte))
    } else {
        (text, run_byte)
    };
    let dom_byte = map_run_byte_to_dom(
        mapped_text,
        dom_text,
        mapped_byte,
        run.style.text_transform,
    )
    .min(dom_text.len());
    let dom_byte = floor_char_boundary(dom_text, dom_byte);
    let utf16 = dom_text[..dom_byte].encode_utf16().count();
    Some((run.text_node, utf16))
}

fn collect_node_runs<'a>(
    ln: &'a LayoutNode,
    text_node: NodeId,
    out: &mut Vec<&'a TextRun>,
) {
    for run in &ln.text_runs {
        if run.text_node == text_node && run.style_node != NodeId(0) && !run.style.visibility_hidden
        {
            out.push(run);
        }
    }
    for child in ln.children() {
        collect_node_runs(child, text_node, out);
    }
}

fn caret_in_run(
    fonts: &mut FontSystem,
    run: &TextRun,
    local_u16: usize,
    zoom: f32,
) -> Option<Rect> {
    let byte = utf16_to_byte(&run.text, local_u16).min(run.text.len());
    let byte = floor_char_boundary(&run.text, byte);
    let col = run.text[..byte].chars().count();
    let xs = fonts.styled_positions(&run.text, &run.style, zoom);
    let x = xs
        .get(col)
        .copied()
        .or_else(|| xs.last().copied())
        .unwrap_or(0.0);
    Some(Rect {
        x: run.rect.x + x,
        y: run.rect.y,
        width: 1.6,
        height: run.rect.height,
    })
}

/// Converts a DOM UTF-16 offset inside the aligned run window into an offset
/// in the laid-out run text (`logical` is the post-transform layout string).
fn local_offset_in_run(
    logical: &str,
    run_text: &str,
    pairs: &[(usize, usize)],
    dom_text: &str,
    utf16_offset: usize,
    start_u16: usize,
) -> usize {
    if pairs.is_empty() {
        return utf16_offset.saturating_sub(start_u16);
    }
    let target_dom = floor_char_boundary(dom_text, utf16_to_byte(dom_text, utf16_offset));
    let mut run_byte = None;
    for &(rb, db) in pairs {
        if db >= target_dom {
            run_byte = Some(rb);
            break;
        }
    }
    let Some(rb) = run_byte else {
        return logical.encode_utf16().count().min(run_text.encode_utf16().count());
    };
    let rb = floor_char_boundary(logical, rb.min(logical.len()));
    let local = logical[..rb].encode_utf16().count();
    local.min(run_text.encode_utf16().count())
}

fn caret_rect_in_runs(
    fonts: &mut FontSystem,
    doc: &Document,
    text_node: NodeId,
    utf16_offset: usize,
    zoom: f32,
    runs: &[&TextRun],
) -> Option<Rect> {
    if runs.is_empty() {
        return None;
    }
    let dom_text = match doc.nodes.get(text_node.0).map(|n| &n.kind) {
        Some(NodeKind::Text(t)) => t.as_str(),
        _ => return None,
    };
    let mut cursor = 0usize;
    let mut fallback: Option<(&TextRun, usize)> = None;
    for &run in runs {
        let logical = run.logical_text.as_deref().unwrap_or(run.text.as_str());
        let (pairs, start_byte, end_byte) =
            align_run_window(logical, dom_text, cursor, run.style.text_transform);
        let start_byte = floor_char_boundary(dom_text, start_byte.min(dom_text.len()));
        let end_byte =
            floor_char_boundary(dom_text, end_byte.max(start_byte).min(dom_text.len()));
        let start_u16 = dom_text[..start_byte].encode_utf16().count();
        let end_u16 = dom_text[..end_byte].encode_utf16().count();
        if utf16_offset >= start_u16 && utf16_offset <= end_u16 {
            let local =
                local_offset_in_run(logical, &run.text, &pairs, dom_text, utf16_offset, start_u16);
            let local = logical_run_offset(run, local);
            return caret_in_run(fonts, run, local, zoom);
        }
        fallback = Some((
            run,
            if utf16_offset < start_u16 {
                0
            } else {
                logical_run_offset(run, logical.encode_utf16().count())
            },
        ));
        cursor = end_byte.max(cursor);
    }
    fallback.and_then(|(run, local)| caret_in_run(fonts, run, local, zoom))
}

/// Returns the page-space caret rectangle for a collapsed selection point in
/// `text_node` at `utf16_offset`.
pub fn content_editable_caret_rect(
    tree: &LayoutTree,
    fonts: &mut FontSystem,
    doc: &Document,
    text_node: NodeId,
    utf16_offset: usize,
    zoom: f32,
) -> Option<Rect> {
    let mut runs = Vec::new();
    collect_node_runs(&tree.root, text_node, &mut runs);
    caret_rect_in_runs(fonts, doc, text_node, utf16_offset, zoom, &runs)
}

// ---------------------------------------------------------------------------
// Line geometry used by vertical caret movement and empty-line caret painting.
// ---------------------------------------------------------------------------

fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "address" | "article" | "aside" | "blockquote" | "dd" | "details" | "dialog"
            | "div" | "dl" | "dt" | "fieldset" | "figcaption" | "figure" | "footer"
            | "form" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "header" | "li"
            | "main" | "nav" | "ol" | "p" | "pre" | "section" | "summary" | "table"
            | "tbody" | "td" | "tfoot" | "th" | "thead" | "tr" | "ul"
    )
}

fn skipped_tag(tag: &str) -> bool {
    matches!(
        tag,
        "script" | "style" | "template" | "noscript" | "input" | "textarea" | "select"
            | "button"
    )
}

/// Explicit `contenteditable` state of `node`, if it sets one. The empty
/// attribute value is the HTML `true` state.
fn contenteditable_override(doc: &Document, node: NodeId) -> Option<bool> {
    let el = doc.as_element(node)?;
    let v = el.get_attr("contenteditable")?;
    if v.eq_ignore_ascii_case("false") {
        Some(false)
    } else if v.is_empty()
        || v.eq_ignore_ascii_case("true")
        || v.eq_ignore_ascii_case("plaintext-only")
    {
        Some(true)
    } else {
        None
    }
}

/// True when `node` is inside editable content of `host`: an explicit
/// `contenteditable="false"` island (or empty value, which is `true`) resets
/// editability.
fn editable_at(doc: &Document, host: NodeId, node: NodeId) -> bool {
    let mut cur = Some(node);
    for _ in 0..4096 {
        let Some(id) = cur else { return false };
        if id == host {
            return true;
        }
        if let Some(flag) = contenteditable_override(doc, id) {
            return flag;
        }
        cur = doc.nodes.get(id.0).and_then(|n| n.parent);
    }
    false
}

fn find_layout_node<'a>(ln: &'a LayoutNode, target: NodeId) -> Option<&'a LayoutNode> {
    if ln.dom_node == Some(target) {
        return Some(ln);
    }
    for child in ln.children() {
        if let Some(found) = find_layout_node(child, target) {
            return Some(found);
        }
    }
    None
}

fn collect_line_contexts<'a>(
    ln: &'a LayoutNode,
    host: NodeId,
    doc: &Document,
    out: &mut Vec<&'a LayoutNode>,
) {
    if let Some(dom) = ln.dom_node
        && dom != host
        && run_in_host(doc, dom, host)
        && let Some(el) = doc.as_element(dom)
        && (is_block_tag(&el.tag_name) || !ln.text_runs.is_empty())
    {
        out.push(ln);
    }
    for child in ln.children() {
        collect_line_contexts(child, host, doc, out);
    }
}

fn line_height_of(style: &ComputedStyle) -> f32 {
    if style.line_height > 0.0 {
        style.line_height
    } else if style.font_size > 0.0 {
        style.font_size * 1.2
    } else {
        19.2
    }
}

#[derive(Clone, Copy)]
enum InlineEvent {
    Text(NodeId),
    Br,
}

#[derive(Default)]
struct ContextEvents {
    events: Vec<InlineEvent>,
    boundaries: HashMap<(NodeId, usize), usize>,
}

fn collect_context_events(
    doc: &Document,
    node: NodeId,
    skip: &HashSet<NodeId>,
    editable: bool,
    out: &mut ContextEvents,
) {
    let kids = doc.children(node);
    for (index, child) in kids.iter().copied().enumerate() {
        out.boundaries.insert((node, index), out.events.len());
        if skip.contains(&child) {
            continue;
        }
        match doc.nodes.get(child.0).map(|n| &n.kind) {
            Some(NodeKind::Text(_)) => {
                if editable {
                    out.events.push(InlineEvent::Text(child));
                }
            }
            Some(NodeKind::Element(el)) => {
                if skipped_tag(&el.tag_name) {
                    continue;
                }
                let child_editable = contenteditable_override(doc, child).unwrap_or(editable);
                if !child_editable {
                    continue;
                }
                if el.tag_name == "br" {
                    out.events.push(InlineEvent::Br);
                    continue;
                }
                collect_context_events(doc, child, skip, child_editable, out);
            }
            _ => {}
        }
    }
    out.boundaries.insert((node, kids.len()), out.events.len());
}

struct LineGeom<'a> {
    y: f32,
    height: f32,
    x_start: f32,
    x_end: f32,
    runs: Vec<&'a TextRun>,
    anchor: Option<(NodeId, usize)>,
}

struct ContextGeom<'a> {
    layout: &'a LayoutNode,
    events: ContextEvents,
    lines: Vec<LineGeom<'a>>,
}

/// Visible text runs of one editing host, indexed by DOM text node. Built
/// with a single walk of the host layout subtree; every lookup replaces a
/// full layout-tree walk.
struct HostTextRuns<'a> {
    host_layout: Option<&'a LayoutNode>,
    /// Runs in layout-tree order (logical order for the caret text mapping).
    by_text: HashMap<NodeId, Vec<&'a TextRun>>,
    /// The same runs sorted by visual position for line geometry.
    sorted_by_text: HashMap<NodeId, Vec<&'a TextRun>>,
}

impl<'a> HostTextRuns<'a> {
    fn build(tree: &'a LayoutTree, host: NodeId) -> Self {
        #[cfg(test)]
        HOST_RUN_INDEX_BUILDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let host_layout = find_layout_node(&tree.root, host);
        // Inline editing hosts may be flattened into an ancestor's inline
        // context (no layout node of their own); fall back to the whole tree so
        // the run-based caret path keeps working for them.
        let walk_root = host_layout.unwrap_or(&tree.root);
        let mut by_text: HashMap<NodeId, Vec<&'a TextRun>> = HashMap::new();
        let mut stack = vec![walk_root];
        while let Some(ln) = stack.pop() {
            for run in &ln.text_runs {
                if run.style_node == NodeId(0) || run.style.visibility_hidden {
                    continue;
                }
                by_text.entry(run.text_node).or_default().push(run);
            }
            for child in ln.children().iter().rev() {
                stack.push(child);
            }
        }
        let mut sorted_by_text = by_text.clone();
        for runs in sorted_by_text.values_mut() {
            runs.sort_by(|a, b| {
                a.rect
                    .y
                    .total_cmp(&b.rect.y)
                    .then(a.rect.x.total_cmp(&b.rect.x))
            });
        }
        Self {
            host_layout,
            by_text,
            sorted_by_text,
        }
    }

    fn runs(&self, node: NodeId) -> &[&'a TextRun] {
        self.by_text.get(&node).map_or(&[], |v| v.as_slice())
    }

    fn sorted_runs(&self, node: NodeId) -> &[&'a TextRun] {
        self.sorted_by_text
            .get(&node)
            .map_or(&[], |v| v.as_slice())
    }
}

struct BuiltContexts<'a> {
    list: Vec<ContextGeom<'a>>,
    by_dom: HashMap<NodeId, usize>,
}

fn build_context_lines<'a>(
    layout: &'a LayoutNode,
    dom: NodeId,
    events: &ContextEvents,
    runs: &HostTextRuns<'a>,
) -> Vec<LineGeom<'a>> {
    let line_h = line_height_of(&layout.style);
    let content_x = layout.dims.content.x;
    let content_y = layout.dims.content.y;
    let content_w = layout.dims.content.width;
    let mut lines: Vec<LineGeom<'a>> = Vec::new();
    let mut segment: Vec<NodeId> = Vec::new();
    let mut segment_anchor: Option<(NodeId, usize)> = None;
    let finish_segment = |segment: &mut Vec<NodeId>,
                          anchor: &mut Option<(NodeId, usize)>,
                          lines: &mut Vec<LineGeom<'a>>| {
        let mut seg_runs: Vec<&'a TextRun> = Vec::new();
        for &tn in segment.iter() {
            seg_runs.extend_from_slice(runs.runs(tn));
        }
        seg_runs.sort_by(|a, b| {
            a.rect
                .y
                .total_cmp(&b.rect.y)
                .then(a.rect.x.total_cmp(&b.rect.x))
        });
        let mut produced = false;
        let mut i = 0usize;
        while i < seg_runs.len() {
            let y = seg_runs[i].rect.y;
            let mut group = vec![seg_runs[i]];
            i += 1;
            while i < seg_runs.len() && (seg_runs[i].rect.y - y).abs() <= 0.75 {
                group.push(seg_runs[i]);
                i += 1;
            }
            group.sort_by(|a, b| a.rect.x.total_cmp(&b.rect.x));
            let mut height = 0.0f32;
            for run in &group {
                height = height.max(run.rect.bottom() - y);
            }
            if height <= 0.0 {
                height = line_h;
            }
            let x_start = group
                .iter()
                .map(|r| r.rect.x)
                .fold(f32::INFINITY, f32::min);
            let x_end = group
                .iter()
                .map(|r| r.rect.right())
                .fold(f32::NEG_INFINITY, f32::max);
            lines.push(LineGeom {
                y,
                height,
                x_start,
                x_end,
                runs: group,
                anchor: None,
            });
            produced = true;
        }
        if !produced {
            let y = lines
                .last()
                .map(|line| line.y + line.height)
                .unwrap_or(content_y);
            let anchor_point = anchor
                .clone()
                .or_else(|| segment.first().copied().map(|tn| (tn, 0)))
                .unwrap_or((dom, 0));
            lines.push(LineGeom {
                y,
                height: line_h,
                x_start: content_x,
                x_end: content_x + content_w.max(0.0),
                runs: Vec::new(),
                anchor: Some(anchor_point),
            });
        }
        segment.clear();
        *anchor = None;
    };
    for idx in 0..events.events.len() {
        match events.events[idx] {
            InlineEvent::Text(tn) => {
                if segment.is_empty() && segment_anchor.is_none() {
                    segment_anchor = Some((tn, 0));
                }
                segment.push(tn);
            }
            InlineEvent::Br => {
                let anchor = segment_anchor
                    .take()
                    .or_else(|| Some((dom, 0)))
                    .unwrap_or((dom, 0));
                let mut a = Some(anchor);
                finish_segment(&mut segment, &mut a, &mut lines);
            }
        }
    }
    let trailing_break = matches!(events.events.last(), Some(InlineEvent::Br));
    if !segment.is_empty() || !trailing_break {
        let anchor = segment_anchor
            .take()
            .or_else(|| Some((dom, 0)))
            .unwrap_or((dom, 0));
        let mut a = Some(anchor);
        finish_segment(&mut segment, &mut a, &mut lines);
    }
    if lines.is_empty() {
        lines.push(LineGeom {
            y: content_y,
            height: line_h,
            x_start: content_x,
            x_end: content_x + content_w.max(0.0),
            runs: Vec::new(),
            anchor: Some((dom, 0)),
        });
    }
    lines
}

fn build_contexts<'a>(
    doc: &'a Document,
    host: NodeId,
    runs: &HostTextRuns<'a>,
) -> BuiltContexts<'a> {
    #[cfg(test)]
    CONTEXT_BUILDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let Some(host_layout) = runs.host_layout else {
        return BuiltContexts {
            list: Vec::new(),
            by_dom: HashMap::new(),
        };
    };
    let mut candidates: Vec<&'a LayoutNode> = Vec::new();
    candidates.push(host_layout);
    for child in host_layout.children() {
        collect_line_contexts(child, host, doc, &mut candidates);
    }
    // Which candidates nest inside each candidate: walk each candidate's DOM
    // ancestors once instead of the old pairwise O(C^2 * depth) scan.
    let mut index_of: HashMap<NodeId, Vec<usize>> = HashMap::new();
    for (i, ln) in candidates.iter().enumerate() {
        if let Some(d) = ln.dom_node {
            index_of.entry(d).or_default().push(i);
        }
    }
    let mut skip_sets: Vec<HashSet<NodeId>> = vec![HashSet::new(); candidates.len()];
    for ln in candidates.iter() {
        let Some(dom) = ln.dom_node else { continue };
        let mut cur = dom;
        let mut steps = 0usize;
        while let Some(parent) = doc.nodes.get(cur.0).and_then(|n| n.parent) {
            steps += 1;
            if steps > 4096 {
                break;
            }
            if let Some(pis) = index_of.get(&parent) {
                for &pi in pis {
                    skip_sets[pi].insert(dom);
                }
            }
            cur = parent;
        }
    }
    let mut list: Vec<ContextGeom<'a>> = Vec::new();
    let mut by_dom: HashMap<NodeId, usize> = HashMap::new();
    for (idx, layout) in candidates.iter().copied().enumerate() {
        let Some(dom) = layout.dom_node else {
            continue;
        };
        if dom != host && !run_in_host(doc, dom, host) {
            continue;
        }
        if doc.as_element(dom).is_none() {
            continue;
        }
        let skip = &skip_sets[idx];
        let mut events = ContextEvents::default();
        let root_editable = editable_at(doc, host, dom);
        collect_context_events(doc, dom, skip, root_editable, &mut events);
        let has_child_contexts = doc.children(dom).iter().any(|c| skip.contains(c));
        if events.events.is_empty() && has_child_contexts {
            continue;
        }
        let lines = build_context_lines(layout, dom, &events, runs);
        by_dom.entry(dom).or_insert(list.len());
        list.push(ContextGeom {
            layout,
            events,
            lines,
        });
    }
    BuiltContexts { list, by_dom }
}

/// Deepest line context whose DOM node is an ancestor of `node`.
fn deepest_context_index(
    doc: &Document,
    by_dom: &HashMap<NodeId, usize>,
    node: NodeId,
) -> Option<usize> {
    let mut cur = Some(node);
    for _ in 0..4096 {
        let id = cur?;
        if let Some(&idx) = by_dom.get(&id) {
            return Some(idx);
        }
        cur = doc.nodes.get(id.0).and_then(|n| n.parent);
    }
    None
}

fn context_point_events(
    ctx: &ContextGeom<'_>,
    doc: &Document,
    node: NodeId,
    offset: usize,
) -> Option<(usize, Option<(NodeId, usize)>)> {
    match doc.nodes.get(node.0).map(|n| &n.kind) {
        Some(NodeKind::Text(_)) => {
            let event_idx = ctx
                .events
                .events
                .iter()
                .position(|ev| matches!(ev, InlineEvent::Text(t) if *t == node))?;
            Some((event_idx, Some((node, offset))))
        }
        Some(NodeKind::Element(_)) | Some(NodeKind::DocumentFragment) => {
            let pos = ctx.events.boundaries.get(&(node, offset)).copied()?;
            Some((pos, None))
        }
        _ => None,
    }
}

fn line_based_caret_rect(
    doc: &Document,
    contexts: &[ContextGeom<'_>],
    by_dom: &HashMap<NodeId, usize>,
    runs: &HostTextRuns<'_>,
    node: NodeId,
    offset: usize,
) -> Option<Rect> {
    let ctx_idx = deepest_context_index(doc, by_dom, node)?;
    let ctx = contexts.get(ctx_idx)?;
    let (pos, at_text) = context_point_events(ctx, doc, node, offset)?;
    let events = &ctx.events.events;
    let prev_idx = (0..pos).rev().find(|&idx| match events.get(idx) {
        Some(InlineEvent::Text(tn)) => !runs.sorted_runs(*tn).is_empty(),
        _ => false,
    });
    let prev_run = prev_idx.and_then(|pi| match events.get(pi) {
        Some(InlineEvent::Text(tn)) => runs.sorted_runs(*tn).last().copied(),
        _ => None,
    });
    let next_start = if at_text.is_some() { pos + 1 } else { pos };
    let next_idx = (next_start..events.len()).find(|&idx| match events.get(idx) {
        Some(InlineEvent::Text(tn)) => !runs.sorted_runs(*tn).is_empty(),
        _ => false,
    });
    let next_run = next_idx.and_then(|ni| match events.get(ni) {
        Some(InlineEvent::Text(tn)) => runs.sorted_runs(*tn).first().copied(),
        _ => None,
    });
    let anchor_line = if prev_run.is_none() && next_run.is_none() {
        ctx.lines
            .iter()
            .find(|line| line.anchor == Some((node, offset)))
    } else {
        None
    };
    let left_x = ctx.layout.dims.content.x;
    let top_y = ctx.layout.dims.content.y;
    let line_h = line_height_of(&ctx.layout.style);
    let br_before = prev_idx.map_or(0, |pi| {
        events[pi + 1..pos]
            .iter()
            .filter(|e| matches!(e, InlineEvent::Br))
            .count()
    });
    let br_after = next_idx.map_or(0, |ni| {
        events[next_start..ni]
            .iter()
            .filter(|e| matches!(e, InlineEvent::Br))
            .count()
    });
    let rect = if let Some(line) = anchor_line {
        Rect {
            x: line.x_start,
            y: line.y,
            width: 1.6,
            height: line.height.max(1.0),
        }
    } else if let Some(prev) = prev_run {
        let pr = prev.rect;
        if br_before == 0 {
            Rect {
                x: pr.right(),
                y: pr.y,
                width: 1.6,
                height: pr.height.max(1.0),
            }
        } else {
            Rect {
                x: left_x,
                y: pr.y + pr.height.max(1.0) * br_before as f32,
                width: 1.6,
                height: pr.height.max(1.0),
            }
        }
    } else if let Some(next) = next_run {
        let nr = next.rect;
        if br_after == 0 {
            Rect {
                x: nr.x,
                y: nr.y,
                width: 1.6,
                height: nr.height.max(1.0),
            }
        } else {
            Rect {
                x: left_x,
                y: (nr.y - nr.height.max(1.0) * br_after as f32).max(top_y.min(nr.y)),
                width: 1.6,
                height: nr.height.max(1.0),
            }
        }
    } else {
        Rect {
            x: left_x,
            y: top_y,
            width: 1.6,
            height: line_h,
        }
    };
    Some(rect)
}

/// Maps a paint-text byte offset back to the logical (unreversed) byte offset
/// when `unicode-bidi: bidi-override` reversed grapheme clusters.
fn visual_byte_to_logical(logical: &str, visual: &str, visual_byte: usize) -> usize {
    let visual_byte = floor_char_boundary(visual, visual_byte.min(visual.len()));
    if logical == visual || logical.len() != visual.len() {
        return floor_char_boundary(logical, visual_byte.min(logical.len()));
    }
    let bounds: Vec<usize> = grapheme_boundaries(visual).collect();
    let total = visual.len();
    if bounds.contains(&visual_byte) {
        return total.saturating_sub(visual_byte);
    }
    for w in bounds.windows(2) {
        if visual_byte > w[0] && visual_byte < w[1] {
            // Visual clusters are the logical clusters in reverse order.
            let logical_start = total - w[1];
            return (logical_start + (visual_byte - w[0])).min(logical.len());
        }
    }
    floor_char_boundary(logical, visual_byte.min(logical.len()))
}

/// Maps a logical byte offset inside a reversed (`bidi-override`) run to the
/// byte offset in the painted `visual` string.
fn logical_byte_to_visual(logical: &str, visual: &str, logical_byte: usize) -> usize {
    let logical_byte = floor_char_boundary(logical, logical_byte.min(logical.len()));
    if logical == visual || logical.len() != visual.len() {
        return floor_char_boundary(visual, logical_byte.min(visual.len()));
    }
    let bounds: Vec<usize> = grapheme_boundaries(logical).collect();
    let total = logical.len();
    if bounds.contains(&logical_byte) {
        return total.saturating_sub(logical_byte);
    }
    for w in bounds.windows(2) {
        if logical_byte > w[0] && logical_byte < w[1] {
            let visual_start = total - w[1];
            return (visual_start + (logical_byte - w[0])).min(visual.len());
        }
    }
    floor_char_boundary(visual, logical_byte.min(visual.len()))
}

/// Re-maps a `caret_in_run` offset (which indexes `run.text`) when the run
/// stores its logical text separately because of a bidi override reversal.
fn logical_run_offset(run: &TextRun, logical_u16: usize) -> usize {
    let Some(logical) = run.logical_text.as_deref() else {
        return logical_u16;
    };
    if logical == run.text {
        return logical_u16;
    }
    let logical_byte = utf16_to_byte(logical, logical_u16).min(logical.len());
    let visual_byte = logical_byte_to_visual(logical, &run.text, logical_byte);
    let visual_byte = floor_char_boundary(&run.text, visual_byte.min(run.text.len()));
    run.text[..visual_byte].encode_utf16().count()
}

struct RowLine<'a> {
    runs: Vec<&'a TextRun>,
    anchor: Option<(NodeId, usize)>,
    x_start: f32,
    x_end: f32,
}

fn vertical_target_from<'a>(
    contexts: &[ContextGeom<'a>],
    doc: &Document,
    host: NodeId,
    fonts: &mut FontSystem,
    caret: Rect,
    zoom: f32,
    down: bool,
    goal_x: f32,
) -> Option<(NodeId, usize)> {
    let mut lines: Vec<(f32, f32, RowLine<'a>)> = Vec::new();
    for ctx in contexts {
        for line in &ctx.lines {
            lines.push((
                line.y,
                line.height,
                RowLine {
                    runs: line.runs.clone(),
                    anchor: line.anchor,
                    x_start: line.x_start,
                    x_end: line.x_end,
                },
            ));
        }
    }
    lines.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.2.x_start.total_cmp(&b.2.x_start)));
    let mut rows: Vec<(f32, f32, Vec<RowLine<'a>>)> = Vec::new();
    for (y, height, line) in lines {
        if let Some(last) = rows.last_mut()
            && (last.0 - y).abs() <= 0.75
        {
            last.1 = last.1.max(height);
            last.2.push(line);
        } else {
            rows.push((y, height, vec![line]));
        }
    }
    if rows.len() < 2 {
        return None;
    }
    let key_y = caret.y + caret.height * 0.5;
    let mut current_row = 0usize;
    let mut best_dist = f32::INFINITY;
    for (idx, (y, height, group)) in rows.iter().enumerate() {
        let dist = if key_y < *y {
            *y - key_y
        } else if key_y > y + height {
            key_y - (y + height)
        } else {
            0.0
        };
        let near_x = group
            .iter()
            .any(|l| caret.x >= l.x_start - 1.0 && caret.x <= l.x_end + 1.0);
        let score = if near_x { dist - 0.5 } else { dist };
        if score < best_dist {
            best_dist = score;
            current_row = idx;
        }
    }
    let target_row = if down {
        current_row + 1
    } else {
        current_row.checked_sub(1)?
    };
    let (_, _, group) = rows.get(target_row)?;
    let mut chosen: Option<&RowLine<'a>> = None;
    let mut best_x_dist = f32::INFINITY;
    for line in group {
        let dist = if goal_x < line.x_start {
            line.x_start - goal_x
        } else if goal_x > line.x_end {
            goal_x - line.x_end
        } else {
            0.0
        };
        if dist < best_x_dist {
            best_x_dist = dist;
            chosen = Some(line);
        }
    }
    let line = chosen?;
    if line.runs.is_empty() {
        return Some(line.anchor.unwrap_or((host, 0)));
    }
    let mut best_run: Option<&TextRun> = None;
    let mut best_dist = f32::INFINITY;
    for run in &line.runs {
        let r = run.rect;
        let dist = if goal_x < r.x {
            r.x - goal_x
        } else if goal_x > r.right() {
            goal_x - r.right()
        } else {
            0.0
        };
        if dist < best_dist {
            best_dist = dist;
            best_run = Some(run);
        }
    }
    let run = best_run?;
    let dom_text = match doc.nodes.get(run.text_node.0).map(|n| &n.kind) {
        Some(NodeKind::Text(t)) => t.as_str(),
        _ => run.text.as_str(),
    };
    let off = run_offset_at_x(
        fonts,
        run,
        dom_text,
        goal_x.clamp(run.rect.x, run.rect.right()),
        zoom,
    );
    Some((run.text_node, off))
}

/// Precomputed caret geometry for one editing host.
///
/// Build once per key press and pass it to every geometry query for that
/// press (`caret_rect`, `caret_rect_at`, `vertical_target`). This replaces the
/// previous up-to-three `build_line_geometry` walks per Up/Down key. All
/// methods are read-only and borrow only the layout tree and document the
/// geometry was built from.
pub struct ContentEditableGeometry<'a> {
    tree: &'a LayoutTree,
    doc: &'a Document,
    host: NodeId,
    runs: HostTextRuns<'a>,
    contexts: OnceCell<BuiltContexts<'a>>,
}

impl<'a> ContentEditableGeometry<'a> {
    pub fn new(tree: &'a LayoutTree, doc: &'a Document, host: NodeId) -> Self {
        Self {
            tree,
            doc,
            host,
            runs: HostTextRuns::build(tree, host),
            contexts: OnceCell::new(),
        }
    }

    fn contexts(&self) -> Option<&BuiltContexts<'a>> {
        if self.runs.host_layout.is_none() {
            return None;
        }
        Some(
            self.contexts
                .get_or_init(|| build_contexts(self.doc, self.host, &self.runs)),
        )
    }

    /// Run-based caret rectangle (fast path): one host layout-subtree walk,
    /// no DOM line contexts.
    pub fn caret_rect(
        &self,
        fonts: &mut FontSystem,
        node: NodeId,
        offset: usize,
        zoom: f32,
    ) -> Option<Rect> {
        let runs = self.runs.runs(node);
        if !runs.is_empty() {
            return caret_rect_in_runs(fonts, self.doc, node, offset, zoom, runs);
        }
        // A text node laid out outside the host layout subtree (escaped
        // out-of-flow box): fall back to the whole-tree lookup.
        let is_text = matches!(
            self.doc.nodes.get(node.0).map(|n| &n.kind),
            Some(NodeKind::Text(_))
        );
        if !is_text {
            return None;
        }
        let mut all = Vec::new();
        collect_node_runs(&self.tree.root, node, &mut all);
        caret_rect_in_runs(fonts, self.doc, node, offset, zoom, &all)
    }

    /// Full caret rectangle including empty lines and `<br>`-separated lines.
    pub fn caret_rect_at(
        &self,
        fonts: &mut FontSystem,
        node: NodeId,
        offset: usize,
        zoom: f32,
    ) -> Option<Rect> {
        if let Some(rect) = self.caret_rect(fonts, node, offset, zoom) {
            return Some(rect);
        }
        let built = self.contexts()?;
        line_based_caret_rect(
            self.doc,
            &built.list,
            &built.by_dom,
            &self.runs,
            node,
            offset,
        )
    }

    fn vertical_target_for(
        &self,
        fonts: &mut FontSystem,
        caret: Rect,
        zoom: f32,
        down: bool,
        goal_x: f32,
    ) -> Option<(NodeId, usize)> {
        let built = self.contexts()?;
        vertical_target_from(
            &built.list, self.doc, self.host, fonts, caret, zoom, down, goal_x,
        )
    }

    /// Vertical caret target using the geometry already built for this
    /// key press.
    pub fn vertical_target(
        &self,
        fonts: &mut FontSystem,
        node: NodeId,
        offset: usize,
        zoom: f32,
        down: bool,
        goal_x: f32,
    ) -> Option<(NodeId, usize)> {
        let caret = self.caret_rect_at(fonts, node, offset, zoom)?;
        self.vertical_target_for(fonts, caret, zoom, down, goal_x)
    }
}

/// Returns the page-space caret rectangle for any collapsed DOM point inside
/// `host`, including empty Text nodes and element child offsets (empty lines).
pub fn content_editable_caret_rect_at(
    tree: &LayoutTree,
    fonts: &mut FontSystem,
    doc: &Document,
    host: NodeId,
    node: NodeId,
    offset: usize,
    zoom: f32,
) -> Option<Rect> {
    ContentEditableGeometry::new(tree, doc, host).caret_rect_at(fonts, node, offset, zoom)
}

fn run_offset_at_x(
    fonts: &mut FontSystem,
    run: &TextRun,
    dom_text: &str,
    x: f32,
    zoom: f32,
) -> usize {
    let positions = fonts.styled_positions(&run.text, &run.style, zoom);
    let local = x - run.rect.x;
    let n = run.text.chars().count();
    let byte = if local <= 0.0 {
        0
    } else if local >= run.rect.width {
        run.text.len()
    } else if positions.len() >= 2 {
        let mut best_col = 0usize;
        let mut best_dist = f32::INFINITY;
        for (col, pos) in positions.iter().enumerate() {
            let dist = (local - *pos).abs();
            if dist < best_dist {
                best_dist = dist;
                best_col = col;
            }
        }
        if best_col >= n {
            run.text.len()
        } else if best_col == 0 {
            0
        } else {
            run.text
                .char_indices()
                .nth(best_col)
                .map(|(b, _)| b)
                .unwrap_or(run.text.len())
        }
    } else {
        0
    };
    let byte = floor_char_boundary(&run.text, byte.min(run.text.len()));
    let logical_byte = if let Some(logical) = run.logical_text.as_deref() {
        visual_byte_to_logical(logical, &run.text, byte)
    } else {
        byte
    };
    let dom_byte = map_run_byte_to_dom(
        if let Some(logical) = run.logical_text.as_deref() {
            logical
        } else {
            &run.text
        },
        dom_text,
        logical_byte,
        run.style.text_transform,
    )
    .min(dom_text.len());
    let dom_byte = floor_char_boundary(dom_text, dom_byte);
    dom_text[..dom_byte].encode_utf16().count()
}

/// Moves vertically one visual line from a collapsed point, preserving a
/// visual `goal_x` when layouts are available.
pub fn content_editable_vertical_target(
    tree: &LayoutTree,
    fonts: &mut FontSystem,
    doc: &Document,
    host: NodeId,
    node: NodeId,
    offset: usize,
    zoom: f32,
    down: bool,
    goal_x: f32,
) -> Option<(NodeId, usize)> {
    let geometry = ContentEditableGeometry::new(tree, doc, host);
    geometry.vertical_target(fonts, node, offset, zoom, down, goal_x)
}

/// Returns both the current caret rectangle and the vertical-movement target
/// from a single geometry pass, so one key press walks the host layout
/// subtree once (the caller can use `caret.x` as the preserved `goal_x`).
pub fn content_editable_vertical_step(
    tree: &LayoutTree,
    fonts: &mut FontSystem,
    doc: &Document,
    host: NodeId,
    node: NodeId,
    offset: usize,
    zoom: f32,
    down: bool,
    goal_x: f32,
) -> Option<(Rect, (NodeId, usize))> {
    let geometry = ContentEditableGeometry::new(tree, doc, host);
    let caret = geometry.caret_rect_at(fonts, node, offset, zoom)?;
    let target = geometry.vertical_target_for(fonts, caret, zoom, down, goal_x)?;
    Some((caret, target))
}

/// Outermost editable element enclosing `node` (the contenteditable editing
/// host), mirroring the JS `editing_host` rules for the caret stop chain.
fn caret_host(doc: &Document, from: NodeId) -> Option<NodeId> {
    let mut cur = Some(from);
    let mut host = None;
    for _ in 0..4096 {
        let Some(id) = cur else { break };
        let Some(node) = doc.nodes.get(id.0) else {
            break;
        };
        match &node.kind {
            NodeKind::Element(_) => {
                if let Some(flag) = contenteditable_override(doc, id) {
                    if flag {
                        host = Some(id);
                    } else {
                        break;
                    }
                }
            }
            NodeKind::Document | NodeKind::DocumentFragment => break,
            _ => {}
        }
        cur = node.parent;
    }
    host
}

/// Collects the nearest text-run color and the deepest containing-box color in
/// a single pass. When `host` is known, only that editing host's subtree
/// contributes colors; the walk stops as soon as the host was found and
/// traversed (siblings after it are skipped).
fn sample_caret_colors(
    root: &LayoutNode,
    host: Option<NodeId>,
    caret: Rect,
) -> (Option<[u8; 4]>, Option<[u8; 4]>) {
    fn visit(
        ln: &LayoutNode,
        caret: Rect,
        depth: usize,
        best_run: &mut Option<(f32, [u8; 4])>,
        best_box: &mut Option<(usize, [u8; 4])>,
    ) {
        for run in &ln.text_runs {
            if run.style_node == NodeId(0) || run.style.visibility_hidden {
                continue;
            }
            let r = run.rect;
            let dy = if caret.y + caret.height <= r.y || caret.y >= r.bottom() {
                (caret.y - r.y).abs().min((caret.bottom() - r.bottom()).abs())
            } else {
                0.0
            };
            if dy > 2.0 {
                continue;
            }
            let dx = if caret.x < r.x {
                r.x - caret.x
            } else if caret.x > r.right() {
                caret.x - r.right()
            } else {
                0.0
            };
            let score = dy * 8.0 + dx;
            if best_run.is_none_or(|(s, _)| score < s) {
                *best_run = Some((score, run.style.color.to_rgba_array()));
            }
        }
        let r = ln.dims.content;
        let inside_box = caret.x >= r.x - 1.0
            && caret.x <= r.right() + 1.0
            && caret.y + caret.height * 0.5 >= r.y - 1.0
            && caret.y + caret.height * 0.5 <= r.bottom() + 1.0;
        if inside_box && best_box.is_none_or(|(d, _)| depth >= d) {
            *best_box = Some((depth, ln.style.color.to_rgba_array()));
        }
        for child in ln.children() {
            visit(child, caret, depth + 1, best_run, best_box);
        }
    }
    // One DFS: find the host (when given) and sample its subtree in the same
    // pass, skipping siblings after the host.
    fn seek(
        ln: &LayoutNode,
        host: Option<NodeId>,
        caret: Rect,
        depth: usize,
        best_run: &mut Option<(f32, [u8; 4])>,
        best_box: &mut Option<(usize, [u8; 4])>,
    ) -> bool {
        match host {
            Some(h) if ln.dom_node == Some(h) => {
                visit(ln, caret, depth, best_run, best_box);
                true
            }
            Some(_) => {
                for child in ln.children() {
                    if seek(child, host, caret, depth + 1, best_run, best_box) {
                        return true;
                    }
                }
                false
            }
            None => {
                visit(ln, caret, depth, best_run, best_box);
                true
            }
        }
    }
    let mut best_run = None;
    let mut best_box = None;
    seek(root, host, caret, 0, &mut best_run, &mut best_box);
    (
        best_run.map(|(_, color)| color),
        best_box.map(|(_, color)| color),
    )
}

/// Best-effort caret color for painting, scoped to the editing host.
///
/// Walks the layout subtree of the editing host once, collecting the nearest
/// text-run color and the deepest containing-box color in the same pass (the
/// previous implementation walked the whole tree twice per frame).
///
/// `caret-color` is not modelled by `ComputedStyle` yet, so the CSS
/// `caret-color: auto` case is used: the nearest text run inside the host,
/// then the containing box, then the host's own computed `color`
/// (`currentColor`). An explicit `caret-color` declaration needs a
/// `ComputedStyle` field and is tracked separately.
pub fn content_editable_caret_color(
    tree: &LayoutTree,
    doc: &Document,
    styles: &HashMap<NodeId, ComputedStyle>,
    focused: Option<NodeId>,
    caret: Rect,
) -> [u8; 4] {
    let host = focused.and_then(|f| {
        // Design mode makes `<body>` the editing host even though it carries
        // no `contenteditable` attribute.
        caret_host(doc, f).or_else(|| (doc.body() == Some(f)).then_some(f))
    });
    let (best_run, best_box) = sample_caret_colors(&tree.root, host, caret);
    if let Some(color) = best_run.or(best_box) {
        return color;
    }
    if let Some(h) = host
        && let Some(style) = styles.get(&h)
    {
        return style.color.to_rgba_array();
    }
    if let Some(f) = focused
        && let Some(style) = styles.get(&f)
    {
        return style.color.to_rgba_array();
    }
    [30, 30, 30, 255]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_window_keeps_utf8_boundaries_for_transforms() {
        let cases = [
            (TextTransform::Uppercase, "ПРИВЕТ", "привет мир", 0usize),
            (TextTransform::Uppercase, "МИР", "привет мир", 12),
            (TextTransform::Lowercase, "hello", "HELLO WORLD", 0),
            (TextTransform::Capitalize, "Привет", "привет мир", 0),
            (TextTransform::Uppercase, "SSTRASSE", "ßtraße", 0),
            (TextTransform::Uppercase, "😀A", "😀a", 0),
        ];
        for (tt, logical, dom, cursor) in cases {
            let (_, start, end) = align_run_window(logical, dom, cursor, tt);
            assert!(
                dom.is_char_boundary(start),
                "{logical:?} start {start} is not a char boundary of {dom:?}"
            );
            assert!(
                dom.is_char_boundary(end),
                "{logical:?} end {end} is not a char boundary of {dom:?}"
            );
            assert!(start <= end && end <= dom.len());
        }

        // The second Cyrillic word must map onto the second DOM word.
        let (_, start, end) =
            align_run_window("МИР", "привет мир", 12, TextTransform::Uppercase);
        assert_eq!(&"привет мир"[start..end], "мир");

        // `ß` expands to `SS`: one DOM character consumes two layout chars.
        let (_, start, end) = align_run_window("SSTRASSE", "ßtraße", 0, TextTransform::Uppercase);
        assert_eq!(&"ßtraße"[start..end], "ßtraße");

        // An expanding word followed by multibyte text keeps every offset on a
        // character boundary (the old `cursor + logical.len()` fallback sliced
        // through `у` and panicked in `utf16` counting).
        let (_, start, end) = align_run_window("МИРУ", "ßa миру", 3, TextTransform::Uppercase);
        assert_eq!(&"ßa миру"[start..end], "миру");

        // Emoji surrogate pair: cursor after the emoji maps inside `мир`.
        let (_, start, end) = align_run_window("МИР", "😀 мир", 4, TextTransform::Uppercase);
        assert_eq!(&"😀 мир"[start..end], "мир");
    }

    #[test]
    fn map_run_byte_to_dom_is_case_and_multibyte_safe() {
        let dom = "ßa миру";
        let byte = map_run_byte_to_dom("SSA МИРУ", dom, 4, TextTransform::Uppercase);
        assert!(dom.is_char_boundary(byte));
        // Byte 4 in "SSA МИРУ" is right after the space, so the DOM boundary
        // is the start of the second word.
        assert_eq!(&dom[..byte], "ßa ");
    }

    #[test]
    fn caret_rect_survives_text_transform_and_multibyte_text() {
        use ferrum_css::{InteractionState, MediaViewport, compute_styles};
        use ferrum_html::parse_html;

        let mut fonts = FontSystem::new();
        let cases = [
            ("uppercase", "привет мир", 9usize),
            ("lowercase", "ПРИВЕТ МИР", 9),
            ("capitalize", "привет мир", 9),
            ("none", "😀 мир", 5),
        ];
        for (transform, text, offset) in cases {
            let html = format!(
                r#"<!doctype html><body style="margin:0"><div id="ed" contenteditable="true" style="width:420px;height:60px;font-size:20px;font-family:monospace;line-height:28px;text-transform:{transform}">{text}</div></body>"#
            );
            let doc = parse_html(&html);
            let styles = compute_styles(
                &doc,
                &[],
                MediaViewport {
                    width: 440.0,
                    height: 100.0,
                    dark_mode: false,
                    reduced_motion: false,
                },
                &InteractionState::default(),
            );
            let images = HashMap::new();
            let tree = crate::build_layout_tree(crate::LayoutContext {
                doc: &doc,
                styles: &styles,
                fonts: &mut fonts,
                images: &images,
                viewport_w: 440.0,
                viewport_h: 100.0,
            });
            let host = doc.get_element_by_id("ed").unwrap();
            let text_node = doc.children(host).into_iter().next().unwrap();
            let caret =
                content_editable_caret_rect_at(&tree, &mut fonts, &doc, host, text_node, offset, 1.0)
                    .unwrap_or_else(|| panic!("caret rect for {transform}"));
            assert!(caret.x.is_finite() && caret.y.is_finite(), "{transform}");
            let bounds = tree.node_bounds[&host];
            assert!(
                caret.x >= bounds.x - 1.0 && caret.x <= bounds.x + bounds.width + 1.0,
                "{transform}: caret {caret:?} outside host {bounds:?}"
            );
        }
    }

    #[test]
    fn caret_host_is_the_outermost_editable_ancestor() {
        let doc = ferrum_html::parse_html(
            r#"<div id="outer" contenteditable="true"><span id="inner">x</span><span id="off" contenteditable="false">y</span><span id="empty" contenteditable="">z</span></div>"#,
        );
        let outer = doc.get_element_by_id("outer").unwrap();
        let inner = doc.get_element_by_id("inner").unwrap();
        let off = doc.get_element_by_id("off").unwrap();
        let empty = doc.get_element_by_id("empty").unwrap();
        assert_eq!(caret_host(&doc, inner), Some(outer));
        assert_eq!(caret_host(&doc, off), None);
        assert_eq!(caret_host(&doc, empty), Some(outer));
    }

    #[test]
    fn caret_color_is_scoped_to_editing_host() {
        use ferrum_css::{InteractionState, MediaViewport, compute_styles};
        use ferrum_html::parse_html;

        let doc = parse_html(
            r#"<!doctype html><body style="margin:0">
            <div id="out" style="position:absolute;top:0;left:0;color:#ff0000">xx</div>
            <div id="host" contenteditable="true" style="position:absolute;top:0;left:0;color:#0000ff">xx</div>
            </body>"#,
        );
        let styles = compute_styles(
            &doc,
            &[],
            MediaViewport {
                width: 200.0,
                height: 100.0,
                dark_mode: false,
                reduced_motion: false,
            },
            &InteractionState::default(),
        );
        let images = HashMap::new();
        let mut fonts = FontSystem::new();
        let tree = crate::build_layout_tree(crate::LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 200.0,
            viewport_h: 100.0,
        });
        let host = doc.get_element_by_id("host").unwrap();
        let text_node = doc.children(host).into_iter().next().unwrap();
        let caret = content_editable_caret_rect_at(&tree, &mut fonts, &doc, host, text_node, 0, 1.0)
            .expect("caret at host start");
        // The red run outside `host` sits at the same point; color sampling
        // must stay inside the editing host and return its blue run.
        let color = content_editable_caret_color(&tree, &doc, &styles, Some(host), caret);
        assert_eq!(color, [0, 0, 255, 255]);
    }

    #[test]
    fn vertical_target_builds_host_run_index_once() {
        use ferrum_css::{InteractionState, MediaViewport, compute_styles};
        use ferrum_html::parse_html;

        let doc = parse_html(
            r#"<!doctype html><body style="margin:0"><div id="ed" contenteditable="true" style="width:200px;font-size:16px;font-family:monospace;line-height:20px">aa<br>bb<br>cc</div></body>"#,
        );
        let styles = compute_styles(
            &doc,
            &[],
            MediaViewport {
                width: 400.0,
                height: 300.0,
                dark_mode: false,
                reduced_motion: false,
            },
            &InteractionState::default(),
        );
        let images = HashMap::new();
        let mut fonts = FontSystem::new();
        let tree = crate::build_layout_tree(crate::LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 400.0,
            viewport_h: 300.0,
        });
        let host = doc.get_element_by_id("ed").unwrap();
        let first_text = doc.children(host).into_iter().next().unwrap();
        HOST_RUN_INDEX_BUILDS.store(0, std::sync::atomic::Ordering::Relaxed);
        CONTEXT_BUILDS.store(0, std::sync::atomic::Ordering::Relaxed);
        let target = content_editable_vertical_target(
            &tree,
            &mut fonts,
            &doc,
            host,
            first_text,
            0,
            1.0,
            true,
            0.0,
        );
        assert!(
            target.is_some(),
            "vertical movement between <br> lines must resolve"
        );
        assert_eq!(
            HOST_RUN_INDEX_BUILDS.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "one Up/Down key press must build the host run index once"
        );
        assert_eq!(
            CONTEXT_BUILDS.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "one Up/Down key press must build the host contexts once"
        );
        // Reusing a prebuilt geometry must not rebuild the index or contexts.
        HOST_RUN_INDEX_BUILDS.store(0, std::sync::atomic::Ordering::Relaxed);
        CONTEXT_BUILDS.store(0, std::sync::atomic::Ordering::Relaxed);
        let geometry = ContentEditableGeometry::new(&tree, &doc, host);
        assert_eq!(
            HOST_RUN_INDEX_BUILDS.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "constructing geometry builds the host run index once"
        );
        let _ = geometry.vertical_target(&mut fonts, first_text, 0, 1.0, true, 0.0);
        let _ = geometry.vertical_target(&mut fonts, first_text, 0, 1.0, true, 0.0);
        let _ = geometry.caret_rect_at(&mut fonts, first_text, 0, 1.0);
        assert_eq!(
            HOST_RUN_INDEX_BUILDS.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "reusing ContentEditableGeometry must not repeat the tree walk"
        );
        assert_eq!(
            CONTEXT_BUILDS.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "reusing ContentEditableGeometry must not rebuild contexts"
        );
    }
}
