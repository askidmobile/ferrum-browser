//! Hit-testing and caret geometry for `contenteditable` editing hosts.

use crate::{LayoutNode, LayoutTree, Rect, TextRun};
use ferrum_css::ComputedStyle;
use ferrum_html::{Document, Namespace, NodeId, NodeKind};
use ferrum_render::FontSystem;
use ferrum_render::text::{grapheme_boundaries, shape_arabic_logical_str};
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

/// Per-thread work counters used by unit tests to assert that one Up/Down key
/// press builds the host run index and line contexts exactly once. Thread-local
/// so parallel tests cannot see each other's increments.
#[cfg(test)]
mod stats {
    use std::cell::Cell;
    thread_local! {
        static HOST_RUN_INDEX_BUILDS: Cell<usize> = Cell::new(0);
        static CONTEXT_BUILDS: Cell<usize> = Cell::new(0);
    }
    pub(super) fn bump_run_index() {
        HOST_RUN_INDEX_BUILDS.with(|c| c.set(c.get() + 1));
    }
    pub(super) fn bump_contexts() {
        CONTEXT_BUILDS.with(|c| c.set(c.get() + 1));
    }
    pub(super) fn run_index_builds() -> usize {
        HOST_RUN_INDEX_BUILDS.with(Cell::get)
    }
    pub(super) fn context_builds() -> usize {
        CONTEXT_BUILDS.with(Cell::get)
    }
    pub(super) fn reset() {
        HOST_RUN_INDEX_BUILDS.with(|c| c.set(0));
        CONTEXT_BUILDS.with(|c| c.set(0));
    }
}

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

fn is_line_separator(ch: char) -> bool {
    matches!(ch, '\n' | '\r')
}

/// Case-insensitive equality that also matches `text-transform` expansions:
/// `ß` lays out as `SS`, `ǰ` as `J\u{30C}`, and Greek `Σ` may lower to final
/// `ς`. Comparing through both case mappings handles every direction.
fn eq_case_insensitive(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(b);
    }
    a.to_uppercase() == b.to_uppercase() || a.to_lowercase() == b.to_lowercase()
}

/// Upper bound on how many layout characters one DOM character can expand to
/// (`ß` -> `SS`, `ǰ` -> `J` + combining caron).
fn max_fold_chars(ch: char) -> usize {
    let mut buf = [0u8; 4];
    let s = ch.encode_utf8(&mut buf);
    s.to_uppercase()
        .chars()
        .count()
        .max(s.to_lowercase().chars().count())
        .max(1)
}

/// Aligns `run` (layout text after `text-transform` and whitespace collapsing)
/// with `dom` (raw text of the same DOM Text node), starting at `from`.
///
/// Returns `(pairs, first_dom)` where `pairs` maps run byte boundaries to DOM
/// byte boundaries and `first_dom` is the DOM byte of the first matched
/// character (`from` when nothing matched). Every DOM offset in `pairs` is a
/// UTF-8 character boundary.
fn align_run_to_dom(run: &str, dom: &str, from: usize) -> (Vec<(usize, usize)>, usize) {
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
            // Preserved line separators (`white-space: pre`) end the previous
            // line's run; they are not the next run's leading indentation.
            if !is_line_separator(rc) {
                while di < dom.len() {
                    let Some(dc) = dom[di..].chars().next() else {
                        break;
                    };
                    if !is_line_separator(dc) {
                        break;
                    }
                    di += dc.len_utf8();
                }
            }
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
                pairs.push((ri, di));
            }
            ri += rc.len_utf8();
            di += dc.len_utf8();
            pairs.push((ri, di));
            continue;
        }
        // One DOM character may expand into several layout characters
        // (`ß` -> `SS`, `İ` -> `i\u{307}`, `ǰ` -> `J\u{30C}`): consume the run
        // prefix that folds to the same DOM character.
        let mut dom_buf = [0u8; 4];
        let dom_s = dc.encode_utf8(&mut dom_buf);
        let max_chars = max_fold_chars(dc);
        let mut consumed = String::new();
        let mut rj = ri;
        let mut matched = false;
        while rj < run.len() {
            let Some(ch) = run[rj..].chars().next() else {
                break;
            };
            consumed.push(ch);
            rj += ch.len_utf8();
            if eq_case_insensitive(&consumed, dom_s) {
                matched = true;
                break;
            }
            if consumed.chars().count() >= max_chars {
                break;
            }
        }
        if !matched {
            break;
        }
        if first_dom.is_none() {
            first_dom = Some(di);
            pairs.push((ri, di));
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
) -> (Vec<(usize, usize)>, usize, usize) {
    let cursor = floor_char_boundary(dom_text, cursor.min(dom_text.len()));
    // An exact substring is the run itself: text without a transform must map
    // literally even when a case-folded alignment would also fit (the tail `A`
    // of `aA` behind a floated `::first-letter` is not the first `a`).
    if let Some((s, e)) = literal_window(logical, dom_text, cursor) {
        return (Vec::new(), s, e);
    }
    let (pairs, first_dom) = align_run_to_dom(logical, dom_text, cursor);
    let start_byte = floor_char_boundary(dom_text, first_dom.min(dom_text.len()));
    let end_byte = pairs
        .last()
        .map(|&(_, d)| floor_char_boundary(dom_text, d.min(dom_text.len())))
        .unwrap_or(start_byte)
        .max(start_byte);
    // A partial alignment may start at a coincidental prefix: with a floated
    // `::first-letter` the remaining `ab` of `aab` is a run of its own and
    // would align to the first `a`. Only a run aligned up to its end is
    // trusted before the literal lookup.
    let complete = pairs.last().is_some_and(|&(r, _)| r == logical.len());
    if (complete && end_byte > start_byte) || logical.is_empty() {
        return (pairs, start_byte, end_byte);
    }
    (pairs, start_byte, end_byte)
}

/// Byte window of the first literal occurrence of `logical` in `dom_text`,
/// preferring the cursor window over an earlier occurrence of the same word.
/// An empty `logical` has no window of its own.
fn literal_window(logical: &str, dom_text: &str, cursor: usize) -> Option<(usize, usize)> {
    if logical.is_empty() {
        return None;
    }
    let found = dom_text
        .get(cursor..)
        .and_then(|rest| rest.find(logical))
        .map(|i| cursor + i)
        .or_else(|| dom_text.find(logical))?;
    let s = floor_char_boundary(dom_text, found);
    let e = floor_char_boundary(dom_text, (s + logical.len()).min(dom_text.len())).max(s);
    Some((s, e))
}

/// Parent in the flattened tree (`slot` distribution, then shadow host at a
/// shadow root boundary), matching how layout traverses `Document::flat_children`.
fn composed_parent(doc: &Document, node: NodeId) -> Option<NodeId> {
    doc.flat_parent(node)
}

fn composed_ancestors(doc: &Document, node: NodeId) -> HashSet<NodeId> {
    let mut ancestors = HashSet::new();
    let mut cur = Some(node);
    for _ in 0..4096 {
        let Some(id) = cur else { break };
        if !ancestors.insert(id) {
            break;
        }
        cur = composed_parent(doc, id);
    }
    ancestors
}

fn run_in_host(doc: &Document, node: NodeId, host: NodeId) -> bool {
    let mut cur = Some(node);
    for _ in 0..4096 {
        let Some(id) = cur else { return false };
        if id == host {
            return true;
        }
        cur = composed_parent(doc, id);
    }
    false
}

fn text_of(doc: &Document, node: NodeId) -> Option<&str> {
    match doc.nodes.get(node.0).map(|n| &n.kind) {
        Some(NodeKind::Text(t)) => Some(t.as_str()),
        _ => None,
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
/// whitespace collapsing) back to a UTF-8 boundary in `dom`, searching from the
/// DOM byte window start `from` of that run.
fn map_run_byte_to_dom(run: &str, dom: &str, byte: usize, from: usize) -> usize {
    let byte = floor_char_boundary(run, byte.min(run.len()));
    let from = floor_char_boundary(dom, from.min(dom.len()));
    if let Some(rest) = dom.get(from..) {
        if rest.starts_with(run) {
            return floor_char_boundary(dom, (from + byte).min(dom.len()));
        }
        if let Some(pos) = rest.find(run) {
            let pos = floor_char_boundary(dom, from + pos);
            return floor_char_boundary(dom, (pos + byte).min(dom.len()));
        }
    }
    let (pairs, first_dom) = align_run_to_dom(run, dom, from);
    floor_char_boundary(
        dom,
        map_align_offset(&pairs, byte, first_dom).min(dom.len()),
    )
}

/// DOM byte window `[start, end)` covered by `target` among the runs of the
/// same text node, walking the preceding runs to advance the cursor.
fn run_window(
    doc: &Document,
    text_node: NodeId,
    runs: &[&TextRun],
    target: &TextRun,
) -> (usize, usize) {
    let Some(dom_text) = text_of(doc, text_node) else {
        return (0, 0);
    };
    let mut cursor = 0usize;
    for &run in runs {
        let logical = run.logical_text.as_deref().unwrap_or(run.text.as_str());
        let (_, start, end) = align_run_window(logical, dom_text, cursor);
        let start = floor_char_boundary(dom_text, start.min(dom_text.len()));
        let end = floor_char_boundary(dom_text, end.max(start).min(dom_text.len()));
        if std::ptr::eq(run, target) {
            return (start, end);
        }
        cursor = end.max(cursor);
    }
    (0, 0)
}

fn is_vertical_rtl(run: &TextRun) -> bool {
    run.vertical_ccw
        || (run.style.direction_rtl
            && !matches!(run.style.writing_mode, ferrum_css::WritingMode::SidewaysLr)
            && run.text.chars().any(|c| {
                matches!(
                    c as u32,
                    0x0590..=0x08FF
                        | 0x200F
                        | 0xFB1D..=0xFDFF
                        | 0xFE70..=0xFEFF
                        | 0x10800..=0x10FFF
                        | 0x1E800..=0x1EFFF
                )
            }))
}

fn run_inline_positions(fonts: &mut FontSystem, run: &TextRun, zoom: f32) -> Vec<f32> {
    if run.vertical && !run.vertical_rotated {
        let step = (run.style.font_size + run.style.letter_spacing).max(0.0) * zoom;
        let count = run.text.chars().count();
        return (0..=count).map(|i| i as f32 * step).collect();
    }
    fonts.styled_positions(&run.text, &run.style, zoom)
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
    let runs = HostTextRuns::build(tree, doc, host);
    let mut best: Option<(&TextRun, NodeId, f32)> = None;
    for &(run, text_node) in runs.all_runs.iter() {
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
        let score = if run.vertical {
            dx * 8.0 + dy
        } else {
            dy * 8.0 + dx
        };
        if best.is_none_or(|(_, _, best_score)| score < best_score) {
            best = Some((run, text_node, score));
        }
    }
    let (run, text_node, _) = best?;
    let text = run.text.as_str();
    let positions = run_inline_positions(fonts, run, zoom);
    let local_inline = if run.vertical {
        if is_vertical_rtl(run) {
            (run.rect.y + run.rect.height) - point.1
        } else {
            point.1 - run.rect.y
        }
    } else {
        point.0 - run.rect.x
    };
    let mut best_col = 0usize;
    let mut best_dist = f32::INFINITY;
    for (col, x) in positions.iter().enumerate() {
        let dist = (local_inline - *x).abs();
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
    let dom_text = text_of(doc, text_node).unwrap_or(text);
    let (mapped_text, mapped_byte) = if let Some(logical) = run_logical_text(run) {
        (logical, visual_byte_to_logical(logical, text, run_byte))
    } else {
        (text, run_byte)
    };
    let (from, _) = run_window(doc, text_node, runs.runs(text_node), run);
    let dom_byte = map_run_byte_to_dom(mapped_text, dom_text, mapped_byte, from)
        .min(dom_text.len());
    let dom_byte = floor_char_boundary(dom_text, dom_byte);
    let utf16 = dom_text[..dom_byte].encode_utf16().count();
    Some((text_node, utf16))
}

fn collect_node_runs<'a>(ln: &'a LayoutNode, text_node: NodeId, out: &mut Vec<&'a TextRun>) {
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

fn caret_in_run(fonts: &mut FontSystem, run: &TextRun, local_u16: usize, zoom: f32) -> Option<Rect> {
    let byte = utf16_to_byte(&run.text, local_u16).min(run.text.len());
    let byte = floor_char_boundary(&run.text, byte);
    let col = run.text[..byte].chars().count();
    let xs = run_inline_positions(fonts, run, zoom);
    let advance = xs
        .get(col)
        .copied()
        .or_else(|| xs.last().copied())
        .unwrap_or(0.0);
    if run.vertical {
        let pos = if is_vertical_rtl(run) {
            (run.rect.height - advance).max(0.0)
        } else {
            advance
        };
        return Some(Rect {
            x: run.rect.x,
            y: run.rect.y + pos,
            width: run.rect.width,
            height: 1.6,
        });
    }
    Some(Rect {
        x: run.rect.x + advance,
        y: run.rect.y,
        width: 1.6,
        height: run.rect.height,
    })
}

/// Converts a DOM UTF-16 offset inside the aligned run window into an offset
/// in the laid-out run text (`logical` is the post-transform layout string).
fn local_offset_in_run(
    logical: &str,
    pairs: &[(usize, usize)],
    dom_text: &str,
    utf16_offset: usize,
    start_u16: usize,
) -> usize {
    let logical_u16 = logical.encode_utf16().count();
    if pairs.is_empty() {
        return utf16_offset.saturating_sub(start_u16).min(logical_u16);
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
        return logical_u16;
    };
    let rb = floor_char_boundary(logical, rb.min(logical.len()));
    logical[..rb].encode_utf16().count().min(logical_u16)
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
    let Some(dom_text) = text_of(doc, text_node) else {
        return None;
    };
    let mut cursor = 0usize;
    // Nearest window for offsets that fall outside every run window (leading
    // or trailing collapsed whitespace): keep the smallest distance instead of
    // overwriting the guess with the last run.
    let mut nearest: Option<(&TextRun, usize, usize)> = None;
    for &run in runs {
        let logical = run.logical_text.as_deref().unwrap_or(run.text.as_str());
        let (pairs, start_byte, end_byte) = align_run_window(logical, dom_text, cursor);
        let start_byte = floor_char_boundary(dom_text, start_byte.min(dom_text.len()));
        let end_byte = floor_char_boundary(dom_text, end_byte.max(start_byte).min(dom_text.len()));
        let start_u16 = dom_text[..start_byte].encode_utf16().count();
        let end_u16 = dom_text[..end_byte].encode_utf16().count();
        if utf16_offset >= start_u16 && utf16_offset <= end_u16 {
            let local =
                local_offset_in_run(logical, &pairs, dom_text, utf16_offset, start_u16);
            let local = logical_run_offset(run, local);
            return caret_in_run(fonts, run, local, zoom);
        }
        let (local, dist) = if utf16_offset < start_u16 {
            (logical_run_offset(run, 0), start_u16 - utf16_offset)
        } else {
            (logical_run_offset(run, logical.encode_utf16().count()), utf16_offset - end_u16)
        };
        if nearest.is_none_or(|(_, _, best)| dist < best) {
            nearest = Some((run, local, dist));
        }
        cursor = end_byte.max(cursor);
    }
    nearest.and_then(|(run, local, _)| caret_in_run(fonts, run, local, zoom))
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

fn is_form_control_tag(tag: &str) -> bool {
    matches!(tag, "input" | "textarea" | "select" | "button")
}

/// Explicit `contenteditable` state of `node` in the HTML namespace, if it
/// sets one. The empty attribute value is the HTML `true` state.
fn contenteditable_override(doc: &Document, node: NodeId) -> Option<bool> {
    let el = doc.as_element(node)?;
    if el.namespace != Namespace::Html {
        return None;
    }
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
        cur = composed_parent(doc, id);
    }
    false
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

/// Visible text runs of one editing host plus the block-level line contexts
/// inside it, collected by a single pruned walk of the layout tree.
///
/// The walk descends through the host's DOM ancestors and anonymous layout
/// boxes, prunes unrelated sibling subtrees, and keeps runs whose DOM text node
/// is a descendant of the host — so inline/flattened hosts and out-of-flow
/// descendants placed outside the host's own layout subtree are still covered.
struct HostTextRuns<'a> {
    host_layout: Option<&'a LayoutNode>,
    /// Runs of each DOM text node, in layout order (logical caret order).
    by_text: HashMap<NodeId, Vec<&'a TextRun>>,
    /// The same runs sorted by visual position, built on first use.
    sorted_by_text: OnceCell<HashMap<NodeId, Vec<&'a TextRun>>>,
    /// All host runs in layout order (for hit-testing the nearest run).
    all_runs: Vec<(&'a TextRun, NodeId)>,
    /// Block-level (or text-bearing) layout nodes strictly inside the host.
    candidates: Vec<&'a LayoutNode>,
}

impl<'a> HostTextRuns<'a> {
    fn build(tree: &'a LayoutTree, doc: &Document, host: NodeId) -> Self {
        #[cfg(test)]
        stats::bump_run_index();
        let ancestors = composed_ancestors(doc, host);
        let mut host_layout: Option<&'a LayoutNode> = None;
        let mut by_text: HashMap<NodeId, Vec<&'a TextRun>> = HashMap::new();
        let mut all_runs: Vec<(&'a TextRun, NodeId)> = Vec::new();
        let mut candidates: Vec<&'a LayoutNode> = Vec::new();
        let mut stack: Vec<(&'a LayoutNode, bool)> = vec![(&tree.root, false)];
        while let Some((ln, inside)) = stack.pop() {
            if host_layout.is_none() && ln.dom_node == Some(host) {
                host_layout = Some(ln);
            }
            let next_inside = match ln.dom_node {
                Some(d) => {
                    if inside
                        || d == host
                        || (!ancestors.contains(&d) && run_in_host(doc, d, host))
                    {
                        true
                    } else if ancestors.contains(&d) {
                        false
                    } else {
                        // Unrelated sibling subtree: the host cannot live here.
                        continue;
                    }
                }
                None => inside,
            };
            // Runs may live on an ancestor's layout node (inline/flattened
            // host), so inspect every non-pruned node and filter by DOM
            // membership instead of relying on `inside`.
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
                    by_text.entry(run.text_node).or_default().push(run);
                    all_runs.push((run, run.text_node));
                }
            }
            if next_inside
                && let Some(d) = ln.dom_node
                && d != host
                && let Some(el) = doc.as_element(d)
                && (is_block_tag(&el.tag_name) || !ln.text_runs.is_empty())
            {
                candidates.push(ln);
            }
            for child in ln.children().iter().rev() {
                stack.push((child, next_inside));
            }
        }
        Self {
            host_layout,
            by_text,
            sorted_by_text: OnceCell::new(),
            all_runs,
            candidates,
        }
    }

    fn runs(&self, node: NodeId) -> &[&'a TextRun] {
        self.by_text.get(&node).map_or(&[], |v| v.as_slice())
    }

    fn sorted_runs(&self, node: NodeId) -> &[&'a TextRun] {
        let sorted = self.sorted_by_text.get_or_init(|| {
            let mut map = self.by_text.clone();
            for runs in map.values_mut() {
                runs.sort_by(|a, b| {
                    a.rect
                        .y
                        .total_cmp(&b.rect.y)
                        .then(a.rect.x.total_cmp(&b.rect.x))
                });
            }
            map
        });
        sorted.get(&node).map_or(&[], |v| v.as_slice())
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

fn build_contexts<'a>(doc: &'a Document, host: NodeId, runs: &HostTextRuns<'a>) -> BuiltContexts<'a> {
    #[cfg(test)]
    stats::bump_contexts();
    let mut candidates: Vec<&'a LayoutNode> = Vec::with_capacity(runs.candidates.len() + 1);
    if let Some(host_layout) = runs.host_layout {
        candidates.push(host_layout);
    }
    candidates.extend(runs.candidates.iter().copied());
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
        while let Some(parent) = composed_parent(doc, cur) {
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
        cur = composed_parent(doc, id);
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

// ---------------------------------------------------------------------------
// `unicode-bidi: bidi-override` + `direction: rtl` runs store their logical
// text next to the reversed, shaped paint text. Offsets are mapped through the
// shaped grapheme clusters the layout reversed instead of comparing byte
// lengths: Arabic shaping collapses Lam-Alef pairs into one ligature character,
// so the logical and painted strings do not have equal lengths.
// ---------------------------------------------------------------------------

struct OverrideCluster {
    shaped_start: usize,
    /// Number of logical characters folded into this shaped cluster (2 for a
    /// mandatory Lam-Alef ligature, otherwise the cluster's char count).
    logical_chars: usize,
}

fn char_to_byte(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map(|(byte, _)| byte)
        .unwrap_or(text.len())
}

/// Original logical text of a `unicode-bidi: bidi-override` RTL run. The
/// layout stores it separately only when reversing changed the string; for
/// palindromic / single-cluster overrides the painted text equals the logical
/// text, but offsets still need the cluster mapping below.
fn run_logical_text(run: &TextRun) -> Option<&str> {
    if let Some(logical) = run.logical_text.as_deref() {
        return Some(logical);
    }
    if run.style.unicode_bidi.is_override() && run.style.direction_rtl {
        return Some(run.text.as_str());
    }
    None
}

/// Shapes `logical` like the layout does and records how many logical
/// characters each shaped grapheme cluster consumes. The layout only reverses
/// the shaped clusters when there are at least two of them (the single-cluster
/// path mirrors the shaped characters in place).
fn override_clusters(logical: &str) -> (String, Vec<OverrideCluster>, bool) {
    let shaped = shape_arabic_logical_str(logical);
    let bounds: Vec<usize> = grapheme_boundaries(&shaped).collect();
    let mut clusters = Vec::with_capacity(bounds.len().saturating_sub(1));
    for win in bounds.windows(2) {
        let cluster = &shaped[win[0]..win[1]];
        let chars = cluster.chars().count();
        let first_is_ligature = cluster
            .chars()
            .next()
            .is_some_and(|c| (0xFEF5..=0xFEFC).contains(&(c as u32)));
        clusters.push(OverrideCluster {
            shaped_start: win[0],
            logical_chars: if first_is_ligature { chars + 1 } else { chars },
        });
    }
    let reversed = bounds.len() > 2;
    (shaped, clusters, reversed)
}

/// Visual byte position of the boundary before shaped cluster `boundary`
/// (`0..=clusters.len()`), in the order the layout paints (reversed for
/// multi-cluster runs, unchanged for a single shaped cluster).
fn override_visual_boundary(
    shaped_len: usize,
    clusters: &[OverrideCluster],
    reversed: bool,
    boundary: usize,
) -> usize {
    let shaped_start = clusters
        .get(boundary)
        .map_or(shaped_len, |cluster| cluster.shaped_start);
    if reversed {
        shaped_len.saturating_sub(shaped_start)
    } else {
        shaped_start
    }
}

/// Offset in the painted text for a caret at `logical_byte`. Offsets inside a
/// shaped ligature have no separate visual stop and snap to its trailing edge.
fn logical_byte_to_visual(logical: &str, visual: &str, logical_byte: usize) -> usize {
    let logical_byte = floor_char_boundary(logical, logical_byte.min(logical.len()));
    let (shaped, clusters, reversed) = override_clusters(logical);
    let total_logical_chars = logical.chars().count();
    let consumed: usize = clusters.iter().map(|c| c.logical_chars).sum();
    if consumed != total_logical_chars || shaped.len() != visual.len() {
        // Shaping did not line up with this run text; fall back to a
        // boundary-safe proportional mapping.
        let lchars = total_logical_chars.max(1);
        let n = logical[..logical_byte].chars().count();
        let vchars = visual.chars().count();
        let target = (n * vchars + lchars - 1) / lchars;
        return char_to_byte(visual, target.min(vchars));
    }
    let n = logical[..logical_byte].chars().count();
    let mut boundary = clusters.len();
    let mut cum = 0usize;
    for (k, cluster) in clusters.iter().enumerate() {
        if n <= cum {
            boundary = k;
            break;
        }
        let end = cum + cluster.logical_chars;
        if n <= end {
            boundary = k + 1;
            break;
        }
        cum = end;
    }
    if n == 0 {
        boundary = 0;
    }
    let pos = override_visual_boundary(shaped.len(), &clusters, reversed, boundary);
    floor_char_boundary(visual, pos.min(visual.len()))
}

/// Logical offset for a caret at `visual_byte` in the painted text: the shaped
/// cluster boundary nearest to the painted position, converted back to a
/// logical character boundary.
fn visual_byte_to_logical(logical: &str, visual: &str, visual_byte: usize) -> usize {
    let visual_byte = floor_char_boundary(visual, visual_byte.min(visual.len()));
    let (shaped, clusters, reversed) = override_clusters(logical);
    let total_logical_chars = logical.chars().count();
    let consumed: usize = clusters.iter().map(|c| c.logical_chars).sum();
    if consumed != total_logical_chars || shaped.len() != visual.len() {
        let vchars = visual.chars().count().max(1);
        let n = visual[..visual_byte].chars().count();
        let lchars = total_logical_chars;
        let target = (n * lchars + vchars / 2) / vchars;
        return char_to_byte(logical, target.min(lchars));
    }
    let mut best_k = 0usize;
    let mut best_dist = usize::MAX;
    for k in 0..=clusters.len() {
        let pos = override_visual_boundary(shaped.len(), &clusters, reversed, k);
        let dist = pos.abs_diff(visual_byte);
        let better = dist < best_dist || (dist == best_dist && k > best_k);
        if better {
            best_dist = dist;
            best_k = k;
        }
    }
    let logical_chars: usize = clusters[..best_k].iter().map(|c| c.logical_chars).sum();
    char_to_byte(logical, logical_chars.min(total_logical_chars))
}

/// Re-maps a caret offset expressed in the logical text to the painted
/// (`run.text`) text when a bidi override reversed the clusters.
fn logical_run_offset(run: &TextRun, logical_u16: usize) -> usize {
    let Some(logical) = run_logical_text(run) else {
        return logical_u16;
    };
    let logical_byte = floor_char_boundary(logical, utf16_to_byte(logical, logical_u16));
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
    runs: &HostTextRuns<'a>,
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
    let dom_text = text_of(doc, run.text_node).unwrap_or(run.text.as_str());
    let (from, _) = run_window(doc, run.text_node, runs.runs(run.text_node), run);
    let off = run_offset_at_x(
        fonts,
        run,
        dom_text,
        goal_x.clamp(run.rect.x, run.rect.right()),
        zoom,
        from,
    );
    Some((run.text_node, off))
}

/// Precomputed caret geometry for one editing host.
///
/// Build once per key press and pass it to every geometry query for that
/// press (`caret_rect`, `caret_rect_at`, `vertical_step`). This replaces the
/// previous up-to-three `build_line_geometry` walks per Up/Down key: the run
/// index is built once in [`Self::new`] and the line contexts lazily on the
/// first query that needs them. All methods are read-only and borrow only the
/// layout tree and document the geometry was built from.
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
            runs: HostTextRuns::build(tree, doc, host),
            contexts: OnceCell::new(),
        }
    }

    fn contexts(&self) -> &BuiltContexts<'a> {
        self.contexts
            .get_or_init(|| build_contexts(self.doc, self.host, &self.runs))
    }

    /// Run-based caret rectangle (fast path): uses the prebuilt run index, no
    /// DOM line contexts.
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
        // A text node whose runs were not indexed (detached or unrelated
        // layout subtree): fall back to the whole-tree lookup.
        if text_of(self.doc, node).is_none() {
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
        let built = self.contexts();
        line_based_caret_rect(
            self.doc,
            &built.list,
            &built.by_dom,
            &self.runs,
            node,
            offset,
        )
    }

    /// Vertical target for an already computed caret rectangle (the caller may
    /// have derived `goal_x` from it).
    pub fn vertical_target_after_caret(
        &self,
        fonts: &mut FontSystem,
        caret: Rect,
        zoom: f32,
        down: bool,
        goal_x: f32,
    ) -> Option<(NodeId, usize)> {
        let built = self.contexts();
        vertical_target_from(
            &built.list,
            &self.runs,
            self.doc,
            self.host,
            fonts,
            caret,
            zoom,
            down,
            goal_x,
        )
    }

    /// Vertical caret target from a DOM point, reusing the geometry already
    /// built for this key press.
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
        self.vertical_target_after_caret(fonts, caret, zoom, down, goal_x)
    }

    /// One Up/Down step: computes the caret rectangle once, derives `goal_x`
    /// from it when the caller has no stored goal, and returns both the caret
    /// and the (possibly absent) vertical target. A missing target does not
    /// discard the caret.
    pub fn vertical_step(
        &self,
        fonts: &mut FontSystem,
        node: NodeId,
        offset: usize,
        zoom: f32,
        down: bool,
        goal_x: Option<f32>,
    ) -> Option<(Rect, Option<(NodeId, usize)>)> {
        let caret = self.caret_rect_at(fonts, node, offset, zoom)?;
        let goal = goal_x.unwrap_or(caret.x);
        let target = self.vertical_target_after_caret(fonts, caret, zoom, down, goal);
        Some((caret, target))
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
    from: usize,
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
    let (mapped_text, logical_byte) = if let Some(logical) = run_logical_text(run) {
        (logical, visual_byte_to_logical(logical, &run.text, byte))
    } else {
        (run.text.as_str(), byte)
    };
    let dom_byte = map_run_byte_to_dom(mapped_text, dom_text, logical_byte, from)
        .min(dom_text.len());
    let dom_byte = floor_char_boundary(dom_text, dom_byte);
    dom_text[..dom_byte].encode_utf16().count()
}

/// Returns the current caret rectangle and the vertical-movement target from a
/// single geometry pass, so one key press walks the host layout tree once. The
/// caller can reuse `caret.x` as the preserved `goal_x` when `goal_x` is
/// `None`. The target may be absent (first/last line) without losing the caret.
pub fn content_editable_vertical_step(
    tree: &LayoutTree,
    fonts: &mut FontSystem,
    doc: &Document,
    host: NodeId,
    node: NodeId,
    offset: usize,
    zoom: f32,
    down: bool,
    goal_x: Option<f32>,
) -> Option<(Rect, Option<(NodeId, usize)>)> {
    ContentEditableGeometry::new(tree, doc, host).vertical_step(
        fonts, node, offset, zoom, down, goal_x,
    )
}

/// Outermost editable element enclosing `node` (the contenteditable editing
/// host). Mirrors the JS `editing_host` rules: HTML namespace only, form
/// controls are never editable, and an explicit `contenteditable="false"`
/// terminates the chain.
fn caret_host(doc: &Document, from: NodeId) -> Option<NodeId> {
    let mut cur = Some(from);
    let mut host = None;
    for _ in 0..4096 {
        let Some(id) = cur else { break };
        let Some(node) = doc.nodes.get(id.0) else {
            break;
        };
        match &node.kind {
            NodeKind::Element(el) => {
                if el.namespace == Namespace::Html && is_form_control_tag(&el.tag_name) {
                    return None;
                }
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
        cur = composed_parent(doc, id);
    }
    host
}

/// Design-mode fallback when the focused node itself is `<body>`, or the
/// document element when the document has no body. Layout has no
/// `Document.designMode` flag, so a focused descendant is never treated as a
/// design-mode host (mirrors JS `is_editing_host`).
fn design_mode_host(doc: &Document, from: NodeId) -> Option<NodeId> {
    if doc.body() == Some(from) {
        return Some(from);
    }
    if doc.body().is_none() && doc.document_element() == Some(from) {
        return Some(from);
    }
    None
}

fn is_form_control_node(doc: &Document, node: NodeId) -> bool {
    doc.as_element(node)
        .is_some_and(|el| el.namespace == Namespace::Html && is_form_control_tag(&el.tag_name))
}

/// Collects the nearest text-run color and the deepest containing-box color in
/// a single pass, restricted to the editing host's DOM subtree.
///
/// The traversal prunes unrelated sibling layout subtrees and accepts runs
/// whose DOM text node is a descendant of the host, so inline/flattened hosts
/// and out-of-flow descendants placed outside the host's own layout box still
/// contribute.
fn sample_caret_colors(
    doc: &Document,
    root: &LayoutNode,
    host: Option<NodeId>,
    caret: Rect,
) -> (Option<[u8; 4]>, Option<[u8; 4]>) {
    struct Acc {
        run: Option<(f32, [u8; 4])>,
        boxed: Option<(usize, [u8; 4])>,
    }
    fn sample(
        ln: &LayoutNode,
        doc: &Document,
        host: Option<NodeId>,
        sample_box: bool,
        caret: Rect,
        depth: usize,
        acc: &mut Acc,
    ) {
        for run in &ln.text_runs {
            if run.style_node == NodeId(0) || run.style.visibility_hidden {
                continue;
            }
            // Runs of a flattened/inline host live on an ancestor's layout
            // node; filter by DOM membership instead of the box position.
            if let Some(h) = host
                && !run_in_host(doc, run.text_node, h)
            {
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
            if acc.run.is_none_or(|(s, _)| score < s) {
                acc.run = Some((score, run.style.color.to_rgba_array()));
            }
        }
        if !sample_box {
            return;
        }
        let r = ln.dims.content;
        let inside_box = caret.x >= r.x - 1.0
            && caret.x <= r.right() + 1.0
            && caret.y + caret.height * 0.5 >= r.y - 1.0
            && caret.y + caret.height * 0.5 <= r.bottom() + 1.0;
        if inside_box && acc.boxed.is_none_or(|(d, _)| depth >= d) {
            acc.boxed = Some((depth, ln.style.color.to_rgba_array()));
        }
    }
    fn walk(
        ln: &LayoutNode,
        doc: &Document,
        host: Option<NodeId>,
        ancestors: &HashSet<NodeId>,
        inside: bool,
        caret: Rect,
        depth: usize,
        acc: &mut Acc,
    ) {
        // Descend into ancestors of the host (inline/flattened hosts live in
        // their ancestors' layout boxes) and into the host's own DOM subtree,
        // but only sample box colors for host descendants: an ancestor box
        // must not contribute a containing-box color.
        let node_inside = match host {
            None => true,
            Some(h) => {
                inside
                    || match ln.dom_node {
                        Some(d) => d == h || run_in_host(doc, d, h),
                        None => false,
                    }
            }
        };
        let ancestor = match (host, ln.dom_node) {
            (Some(_), Some(d)) => ancestors.contains(&d),
            _ => false,
        };
        if ln.dom_node.is_some() && !inside && !node_inside && !ancestor {
            return;
        }
        sample(ln, doc, host, node_inside, caret, depth, acc);
        for child in ln.children() {
            walk(child, doc, host, ancestors, inside || node_inside, caret, depth + 1, acc);
        }
    }
    let ancestors = host
        .map(|h| composed_ancestors(doc, h))
        .unwrap_or_default();
    let mut acc = Acc {
        run: None,
        boxed: None,
    };
    walk(root, doc, host, &ancestors, false, caret, 0, &mut acc);
    (
        acc.run.map(|(_, color)| color),
        acc.boxed.map(|(_, color)| color),
    )
}

/// Best-effort caret color for painting, scoped to the editing host.
///
/// Called once per frame (before the clip loop) and performs a single pruned
/// pass over the host's layout subtree, collecting the nearest text-run color
/// and the deepest containing-box color together.
///
/// `caret-color` is not modelled by `ComputedStyle` yet, so the CSS
/// `caret-color: auto` behaviour is used: the nearest text run inside the host,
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
    // A focused form control is not part of any editing host: use its own
    // computed color instead of sampling an unrestricted whole-page run/box.
    if let Some(f) = focused
        && is_form_control_node(doc, f)
    {
        return styles
            .get(&f)
            .map(|style| style.color.to_rgba_array())
            .unwrap_or([30, 30, 30, 255]);
    }
    // Only an editing host (or an explicit design-mode `<body>`) scopes the
    // color sample. A focused non-host node falls back to its own computed
    // color below instead of sampling an unrestricted whole-page run/box.
    let host = focused.and_then(|f| {
        if let Some(h) = caret_host(doc, f) {
            return Some(h);
        }
        // Design mode makes `<body>` the editing host even though it carries
        // no `contenteditable` attribute. Only the `body`/document element
        // itself is accepted here: layout has no `Document.designMode` flag.
        design_mode_host(doc, f)
    });
    let (best_run, best_box) = host
        .map(|_| sample_caret_colors(doc, &tree.root, host, caret))
        .unwrap_or((None, None));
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
    use ferrum_css::TextTransform;

    /// First DOM text node under `node`, descending into nested elements.
    fn first_text_node(doc: &Document, node: NodeId) -> Option<NodeId> {
        for child in doc.children(node) {
            if matches!(
                doc.nodes.get(child.0).map(|n| &n.kind),
                Some(NodeKind::Text(_))
            ) {
                return Some(child);
            }
            if let Some(found) = first_text_node(doc, child) {
                return Some(found);
            }
        }
        None
    }

    /// Mirrors the layout's RTL override visual order for tests.
    fn override_visual(logical: &str) -> String {
        let shaped = shape_arabic_logical_str(logical);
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
        let bounds: Vec<usize> = grapheme_boundaries(&shaped).collect();
        if bounds.len() <= 2 {
            return shaped.chars().map(mirror).collect();
        }
        let mut out = String::with_capacity(shaped.len());
        for win in bounds.windows(2).rev() {
            let cluster = &shaped[win[0]..win[1]];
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

    fn case_bytes(cases: &[(TextTransform, &str, &str, usize)]) {
        for &(_, logical, dom, cursor) in cases {
            let (_, start, end) = align_run_window(logical, dom, cursor);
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
    }

    #[test]
    fn run_window_keeps_utf8_boundaries_for_transforms() {
        case_bytes(&[
            (TextTransform::Uppercase, "ПРИВЕТ", "привет мир", 0),
            (TextTransform::Uppercase, "МИР", "привет мир", 12),
            (TextTransform::Lowercase, "hello", "HELLO WORLD", 0),
            (TextTransform::Capitalize, "Привет", "привет мир", 0),
            (TextTransform::Uppercase, "SSTRASSE", "ßtraße", 0),
            (TextTransform::Uppercase, "😀A", "😀a", 0),
            (TextTransform::Capitalize, "SSETA", "ßeta", 0),
            (TextTransform::Capitalize, "J\u{30C}EM", "ǰem", 0),
            (TextTransform::Lowercase, "οδος,", "ΟΔΟΣ,", 0),
        ]);

        // The second Cyrillic word must map onto the second DOM word.
        let (_, start, end) = align_run_window("МИР", "привет мир", 12);
        assert_eq!(&"привет мир"[start..end], "мир");

        // Repeated word: the cursor selects the second occurrence, not always
        // the first `find` hit.
        let (_, start, end) = align_run_window("МИР", "привет мир мир", 19);
        assert_eq!(start, 20);
        assert_eq!(&"привет мир мир"[start..end], "мир");

        // `ß` expands to `SS`: one DOM character consumes two layout chars.
        let (_, start, end) = align_run_window("SSTRASSE", "ßtraße", 0);
        assert_eq!(&"ßtraße"[start..end], "ßtraße");

        // `Capitalize` expands `ß` to `SS` as well.
        let (_, start, end) = align_run_window("SSETA", "ßeta", 0);
        assert_eq!(&"ßeta"[start..end], "ßeta");

        // Greek final sigma: `Σ` lowercases to `ς` at the word end.
        let (_, start, end) = align_run_window("οδος,", "ΟΔΟΣ,", 0);
        assert_eq!(&"ΟΔΟΣ,"[start..end], "ΟΔΟΣ,");

        // An expanding word followed by multibyte text keeps every offset on a
        // character boundary (the old `cursor + logical.len()` fallback sliced
        // through `у` and panicked in `utf16` counting).
        let (_, start, end) = align_run_window("МИРУ", "ßa миру", 3);
        assert_eq!(&"ßa миру"[start..end], "миру");

        // Emoji surrogate pair: cursor after the emoji maps inside `мир`.
        let (_, start, end) = align_run_window("МИР", "😀 мир", 4);
        assert_eq!(&"😀 мир"[start..end], "мир");

        // A floated `::first-letter` leaves the tail of `aab` as a run of its
        // own: `ab` must not align to the coincidental first `a`.
        let (_, start, end) = align_run_window("ab", "aab", 0);
        assert_eq!((start, end), (1, 3));
        assert_eq!(&"aab"[start..end], "ab");
        let (_, start, end) = align_run_window("A", "aA", 0);
        assert_eq!((start, end), (1, 2));
        assert_eq!(&"aA"[start..end], "A");
    }

    #[test]
    fn map_run_byte_to_dom_uses_the_run_window_cursor() {
        let dom = "привет мир мир";
        let second = dom.rfind("мир").unwrap();
        assert!(dom.is_char_boundary(second));
        // Uppercase layout run of the last word starts at its own DOM window.
        assert_eq!(map_run_byte_to_dom("МИР", dom, 0, second), second);
        assert_eq!(map_run_byte_to_dom("МИР", dom, 6, second), second + 6);
        // The first word window maps to the first occurrence.
        let first = dom.find("мир").unwrap();
        assert_eq!(map_run_byte_to_dom("МИР", dom, 0, first), first);

        let dom = "ßa миру";
        let byte = map_run_byte_to_dom("SSA МИРУ", dom, 4, 0);
        assert!(dom.is_char_boundary(byte));
        // Byte 4 in "SSA МИРУ" is right after the space, so the DOM boundary
        // is the start of the second word.
        assert_eq!(&dom[..byte], "ßa ");
    }

    #[test]
    fn bidi_override_offsets_follow_the_cluster_reversal() {
        let logical = "abc";
        let visual = override_visual(logical);
        assert_eq!(visual, "cba");
        assert_eq!(logical_byte_to_visual(logical, &visual, 0), 3);
        assert_eq!(logical_byte_to_visual(logical, &visual, 1), 2);
        assert_eq!(logical_byte_to_visual(logical, &visual, 3), 0);
        assert_eq!(visual_byte_to_logical(logical, &visual, 3), 0);
        assert_eq!(visual_byte_to_logical(logical, &visual, 2), 1);
        assert_eq!(visual_byte_to_logical(logical, &visual, 0), 3);

        // A palindrome reverses to the same string, yet the logical cluster
        // order is still reversed, so cluster offsets are not the identity.
        let logical = "aba";
        let visual = override_visual(logical);
        assert_eq!(visual, "aba");
        assert_eq!(logical_byte_to_visual(logical, &visual, 0), 3);
        assert_eq!(logical_byte_to_visual(logical, &visual, 1), 2);
        assert_eq!(logical_byte_to_visual(logical, &visual, 3), 0);
        assert_eq!(visual_byte_to_logical(logical, &visual, 2), 1);
        assert_eq!(visual_byte_to_logical(logical, &visual, 0), 3);

        // Arabic Lam-Alef collapses to one ligature character, so the logical
        // and painted strings differ in length. A single shaped cluster is not
        // reversed by the layout (the mirroring path keeps its order).
        let logical = "لا";
        let visual = override_visual(logical);
        assert_ne!(logical.len(), visual.len());
        for cut in [0usize, 2, 4] {
            let at = logical_byte_to_visual(logical, &visual, cut);
            assert!(visual.is_char_boundary(at), "cut {cut} -> {at}");
        }
        assert_eq!(logical_byte_to_visual(logical, &visual, 0), 0);
        assert_eq!(
            logical_byte_to_visual(logical, &visual, 4),
            visual.len()
        );
        assert_eq!(visual_byte_to_logical(logical, &visual, 0), 0);
        assert_eq!(
            visual_byte_to_logical(logical, &visual, visual.len()),
            logical.len()
        );
        for at in 0..=visual.len() {
            if !visual.is_char_boundary(at) {
                continue;
            }
            let cut = visual_byte_to_logical(logical, &visual, at);
            assert!(logical.is_char_boundary(cut), "visual {at} -> logical {cut}");
        }

        // A single Arabic letter is shaped to one mirrored presentation form
        // (still one cluster), so logical start/end keep visual start/end.
        let logical = "ب";
        let visual = override_visual(logical);
        assert_eq!(logical_byte_to_visual(logical, &visual, 0), 0);
        assert_eq!(
            logical_byte_to_visual(logical, &visual, logical.len()),
            visual.len()
        );
        assert_eq!(visual_byte_to_logical(logical, &visual, 0), 0);
        assert_eq!(
            visual_byte_to_logical(logical, &visual, visual.len()),
            logical.len()
        );

        // Mixed Arabic + Latin override: shaping connects the Arabic letters and
        // the reversal keeps logical cluster boundaries addressable.
        let logical = "aلاb";
        let visual = override_visual(logical);
        for cut in [0usize, 1, 3, 5, 6] {
            let at = logical_byte_to_visual(logical, &visual, cut);
            assert!(visual.is_char_boundary(at), "cut {cut} -> {at}");
            assert!(at <= visual.len());
        }
    }

    #[test]
    fn caret_rect_survives_text_transform_and_multibyte_text() {
        use ferrum_css::{InteractionState, MediaViewport, compute_styles};
        use ferrum_html::parse_html;

        let mut fonts = FontSystem::new();
        let cases = [
            ("uppercase", "привет мир", 9usize, Some(7usize)),
            ("lowercase", "ПРИВЕТ МИР", 9, Some(7)),
            ("capitalize", "привет мир", 9, Some(7)),
            ("capitalize", "ßeta ǰem", 6, Some(5)),
            ("lowercase", "ΟΔΟΣ, ΑΒΓ", 4, None),
            ("none", "😀 мир", 5, Some(3)),
            ("uppercase", "мир мир", 7, Some(4)),
        ];
        for (transform, text, offset, second_start) in cases {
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
            let mut caret_at = |offset: usize| {
                content_editable_caret_rect_at(
                    &tree,
                    &mut fonts,
                    &doc,
                    host,
                    text_node,
                    offset,
                    1.0,
                )
                .unwrap_or_else(|| panic!("caret rect for {transform} {text:?} at {offset}"))
            };
            let caret = caret_at(offset);
            assert!(caret.x.is_finite() && caret.y.is_finite(), "{transform}");
            let bounds = tree.node_bounds[&host];
            assert!(
                caret.x >= bounds.x - 1.0 && caret.x <= bounds.x + bounds.width + 1.0,
                "{transform}: caret {caret:?} outside host {bounds:?}"
            );
            if let Some(start) = second_start {
                // The caret must land inside the second word, not snap back
                // into a repeated first word (the old window-less mapping
                // resolved it to the first occurrence).
                let start_caret = caret_at(start);
                assert!(
                    caret.x > start_caret.x + 1.0,
                    "{transform} {text:?}: offset {offset} must sit right of the second word start {start}: {} vs {}",
                    caret.x,
                    start_caret.x
                );
                if start > 0 {
                    // The second word start sits after the boundary before it
                    // (space or preceding word end).
                    let before = caret_at(start - 1);
                    assert!(
                        start_caret.x > before.x + 0.01,
                        "{transform} {text:?}: second word start {start} must sit after offset {}: {} vs {}",
                        start - 1,
                        start_caret.x,
                        before.x
                    );
                }
            }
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

        // Form controls are never editable hosts.
        let doc = ferrum_html::parse_html(
            r#"<div contenteditable="true"><input id="in"><textarea id="ta"></textarea></div>"#,
        );
        let input = doc.get_element_by_id("in").unwrap();
        let textarea = doc.get_element_by_id("ta").unwrap();
        assert_eq!(caret_host(&doc, input), None);
        assert_eq!(caret_host(&doc, textarea), None);

        // Design-mode fallback only applies to <body> itself (or the document
        // element when there is no body): layout has no `Document.designMode`
        // flag, so a focused descendant must not become a host.
        let doc = ferrum_html::parse_html("<body><p id=\"p\">x</p></body>");
        let body = doc.body().unwrap();
        let p = doc.get_element_by_id("p").unwrap();
        assert_eq!(design_mode_host(&doc, p), None);
        assert_eq!(design_mode_host(&doc, body), Some(body));
        // A parsed HTML document always has a body; the document element is
        // not a design-mode fallback while the body exists.
        let root = doc.document_element().unwrap();
        assert_eq!(design_mode_host(&doc, root), None);
        // Without a body, the document element stands in for it.
        let mut doc = ferrum_html::Document::new();
        let root = doc.root();
        let html = doc.create_element("html", Namespace::Html, Vec::new());
        doc.append_child(root, html);
        assert!(doc.body().is_none());
        assert_eq!(design_mode_host(&doc, html), Some(html));

        // `contenteditable` only applies to HTML elements, never SVG.
        let doc = ferrum_html::parse_html(
            r#"<svg><text id="s" contenteditable="true">x</text></svg>"#,
        );
        let s = doc.get_element_by_id("s").unwrap();
        assert_eq!(contenteditable_override(&doc, s), None);
        assert_eq!(caret_host(&doc, s), None);
    }

    #[test]
    fn out_of_flow_host_index_and_color_stay_inside_the_host() {
        use ferrum_css::{InteractionState, MediaViewport, compute_styles};
        use ferrum_html::parse_html;

        let doc = parse_html(
            r#"<!doctype html><body style="margin:0">
            <div id="out" style="position:absolute;top:0;left:0;color:#ff0000">xx</div>
            <div id="host" contenteditable="true" style="position:relative;margin:20px;color:#0000ff">
                <div id="abs" style="position:absolute;top:0;left:80px;color:#00ff00">yy</div>
                <div id="fix" style="position:fixed;bottom:0;right:0">ww</div>
                <p id="p">zz</p>
            </div>
            </body>"#,
        );
        let styles = compute_styles(
            &doc,
            &[],
            MediaViewport {
                width: 200.0,
                height: 120.0,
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
            viewport_h: 120.0,
        });
        let host = doc.get_element_by_id("host").unwrap();
        let abs = doc.get_element_by_id("abs").unwrap();
        let abs_text = doc.children(abs).into_iter().next().unwrap();
        // The out-of-flow text is indexed for the host (it lives outside the
        // host's own layout box but is a DOM descendant).
        let runs = HostTextRuns::build(&tree, &doc, host);
        assert!(
            !runs.runs(abs_text).is_empty(),
            "absolute descendant runs must be indexed for the host"
        );
        let fixed = doc.get_element_by_id("fix").unwrap();
        let fixed_text = doc.children(fixed).into_iter().next().unwrap();
        assert!(
            !runs.runs(fixed_text).is_empty(),
            "fixed descendant runs must be indexed for the host"
        );
        let caret = content_editable_caret_rect_at(&tree, &mut fonts, &doc, host, abs_text, 0, 1.0)
            .expect("caret in the absolute descendant");
        let color = content_editable_caret_color(&tree, &doc, &styles, Some(host), caret);
        // The green run of the absolute descendant wins over the host's blue
        // fallback and the red run outside the host.
        assert_eq!(color, [0, 255, 0, 255]);
    }

    #[test]
    fn caret_rect_in_runs_keeps_the_nearest_window_for_collapsed_whitespace() {
        use ferrum_css::{InteractionState, MediaViewport, compute_styles};
        use ferrum_html::parse_html;

        let doc = parse_html(
            r#"<!doctype html><body style="margin:0"><div id="ed" contenteditable="true" style="width:420px;height:60px;font-size:20px;font-family:monospace;line-height:28px">   aa   bb   </div></body>"#,
        );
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
        let mut fonts = FontSystem::new();
        let tree = crate::build_layout_tree(crate::LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 440.0,
            viewport_h: 100.0,
        });
        let host = doc.get_element_by_id("ed").unwrap();
        let text = doc.children(host).into_iter().next().unwrap();
        let mut caret_at = |offset: usize| {
            content_editable_caret_rect_at(&tree, &mut fonts, &doc, host, text, offset, 1.0)
                .unwrap_or_else(|| panic!("caret at {offset}"))
        };
        // DOM "   aa   bb   ": runs are "aa" (3..5) and "bb" (8..10); the
        // collapsed whitespace around them belongs to no run window. Each
        // outside offset must snap to the nearest window, not to the last run
        // as the old overwrite fallback did.
        let aa_start = caret_at(3);
        let aa_end = caret_at(5);
        let bb_start = caret_at(8);
        let bb_end = caret_at(10);
        assert!(aa_end.x > aa_start.x + 1.0, "aa run must have width");
        assert!(bb_start.x > aa_end.x + 1.0, "bb run must sit right of aa");
        assert!(bb_end.x > bb_start.x + 1.0, "bb run must have width");
        for lead in [0usize, 1, 2] {
            assert!(
                (caret_at(lead).x - aa_start.x).abs() < 0.01,
                "leading whitespace offset {lead} must snap to the first run start"
            );
        }
        assert!(
            (caret_at(6).x - aa_end.x).abs() < 0.01,
            "offset 6 must snap to the first run end"
        );
        assert!(
            (caret_at(7).x - bb_start.x).abs() < 0.01,
            "offset 7 must snap to the second run start"
        );
        for trail in [11usize, 12] {
            assert!(
                (caret_at(trail).x - bb_end.x).abs() < 0.01,
                "trailing whitespace offset {trail} must snap to the last run end"
            );
        }
    }

    #[test]
    fn caret_host_color_handles_form_controls_and_non_host_focus() {
        use ferrum_css::{InteractionState, MediaViewport, compute_styles};
        use ferrum_html::parse_html;

        let caret = Rect {
            x: 2.0,
            y: 2.0,
            width: 1.6,
            height: 18.0,
        };
        let build = |doc: &Document, styles: &HashMap<NodeId, ComputedStyle>, fonts: &mut FontSystem| {
            let images = HashMap::new();
            crate::build_layout_tree(crate::LayoutContext {
                doc,
                styles,
                fonts,
                images: &images,
                viewport_w: 200.0,
                viewport_h: 100.0,
            })
        };
        // A focused form control returns its own color instead of sampling an
        // unrestricted page-level run with the same caret position.
        let doc = parse_html(
            r#"<!doctype html><body style="margin:0">
            <div id="overlap" style="position:absolute;top:0;left:0;color:#00ff00">gg</div>
            <input id="in" style="position:absolute;top:0;left:0;width:80px;height:20px;color:#0000ff;border:0;padding:0">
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
        let mut fonts = FontSystem::new();
        let tree = build(&doc, &styles, &mut fonts);
        let input = doc.get_element_by_id("in").unwrap();
        let form_color = content_editable_caret_color(&tree, &doc, &styles, Some(input), caret);
        assert_eq!(
            form_color,
            styles[&input].color.to_rgba_array(),
            "focused form control must use its own color, not a page run"
        );

        // A focused descendant of <body> that is not an editing host (no
        // contenteditable) must not treat <body> as a design-mode host and
        // must not sample page runs.
        let doc = parse_html(
            r#"<!doctype html><body style="margin:0;color:#0000ff">
            <p id="p" style="position:absolute;top:0;left:0;color:#ff0000;margin:0">pp</p>
            <div id="overlap2" style="position:absolute;top:0;left:0;color:#00ff00">gg</div>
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
        let mut fonts = FontSystem::new();
        let tree = build(&doc, &styles, &mut fonts);
        let p = doc.get_element_by_id("p").unwrap();
        let color = content_editable_caret_color(&tree, &doc, &styles, Some(p), caret);
        assert_eq!(
            color,
            styles[&p].color.to_rgba_array(),
            "non-host focused descendant must fall back to its own color"
        );
    }

    #[test]
    fn contenteditable_inside_shadow_root_is_indexed_and_sampled() {
        use ferrum_css::{InteractionState, MediaViewport, compute_styles};
        use ferrum_html::{Namespace, ShadowRoot, parse_html};

        let mut doc = parse_html(
            r#"<!doctype html><body style="margin:0"><div id="host" style="width:300px;color:#123456"></div></body>"#,
        );
        let shadow_host = doc.get_element_by_id("host").unwrap();
        let shadow = doc
            .attach_shadow(ShadowRoot {
                host: shadow_host,
                closed: false,
                delegates_focus: false,
                manual: false,
                clonable: false,
                serializable: false,
                declarative: false,
            })
            .expect("shadow root");
        let ed = doc.create_element(
            "div",
            Namespace::Html,
            vec![
                ("id".into(), "ed".into()),
                ("contenteditable".into(), "true".into()),
                (
                    "style".into(),
                    "width:200px;height:40px;font-size:16px;font-family:monospace;color:#0000ff".into(),
                ),
            ],
        );
        doc.append_child(shadow, ed);
        // The inner span is green while the host itself is blue, so the color
        // proves the shadow run was sampled instead of the host fallback.
        let span = doc.create_element(
            "span",
            Namespace::Html,
            vec![("style".into(), "color:#00ff00".into())],
        );
        doc.append_child(ed, span);
        let text = doc.create_text("hello");
        doc.append_child(span, text);

        let styles = compute_styles(
            &doc,
            &[],
            MediaViewport {
                width: 300.0,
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
            viewport_w: 300.0,
            viewport_h: 100.0,
        });
        // The editor inside the shadow tree must be an editing host.
        assert_eq!(caret_host(&doc, ed), Some(ed));
        let runs = HostTextRuns::build(&tree, &doc, ed);
        assert!(
            !runs.runs(text).is_empty(),
            "shadow-tree run must be indexed for its editing host"
        );
        // Caret geometry lands inside the shadow subtree.
        let caret = content_editable_caret_rect_at(&tree, &mut fonts, &doc, ed, text, 0, 1.0)
            .expect("caret in shadow editing host");
        // Hit-testing maps the caret point back to the shadow text node.
        let offset = content_editable_offset(
            &tree,
            &mut fonts,
            &doc,
            ed,
            (caret.x, caret.y + caret.height * 0.5),
            1.0,
        )
        .expect("hit-test inside shadow editing host");
        assert_eq!(offset, (text, 0), "shadow hit test must map back to text start");
        // Color sampling kept the shadow subtree: the green inner run wins
        // over the blue host fallback.
        let color = content_editable_caret_color(&tree, &doc, &styles, Some(ed), caret);
        assert_eq!(color, [0, 255, 0, 255], "shadow run color must win");
    }

    #[test]
    fn bidi_override_caret_round_trips_through_hit_testing() {
        use ferrum_css::{InteractionState, MediaViewport, compute_styles};
        use ferrum_html::parse_html;

        let doc = parse_html(
            r#"<!doctype html><body style="margin:0"><div id="ed" contenteditable="true" style="width:300px;height:40px;font-size:20px;font-family:monospace;unicode-bidi:bidi-override;direction:rtl">abc</div></body>"#,
        );
        let styles = compute_styles(
            &doc,
            &[],
            MediaViewport {
                width: 320.0,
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
            viewport_w: 320.0,
            viewport_h: 100.0,
        });
        let host = doc.get_element_by_id("ed").unwrap();
        let text = doc.children(host).into_iter().next().unwrap();
        let mut xs = Vec::new();
        for offset in 0..=3 {
            let caret = content_editable_caret_rect_at(&tree, &mut fonts, &doc, host, text, offset, 1.0)
                .unwrap_or_else(|| panic!("override caret at {offset}"));
            let point = (caret.x, caret.y + caret.height * 0.5);
            let (node, got) = content_editable_offset(&tree, &mut fonts, &doc, host, point, 1.0)
                .unwrap_or_else(|| panic!("hit test at override offset {offset}"));
            assert_eq!(node, text);
            assert_eq!(got, offset, "override hit test round-trip at offset {offset}");
            xs.push(caret.x);
        }
        // Visual order is reversed: logical offset 0 sits to the right of 3.
        assert!(
            xs[0] > xs[1] && xs[1] > xs[2] && xs[2] > xs[3],
            "override caret X must decrease with logical offset: {xs:?}"
        );
    }

    #[test]
    fn caret_color_is_scoped_to_editing_host() {
        use ferrum_css::{InteractionState, MediaViewport, compute_styles};
        use ferrum_html::parse_html;

        let check = |html: &str, host_id: &str, expected: [u8; 4]| {
            let doc = parse_html(html);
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
            let host = doc.get_element_by_id(host_id).unwrap();
            let text_node = first_text_node(&doc, host).expect("host text node");
            let runs = HostTextRuns::build(&tree, &doc, host);
            assert!(
                !runs.runs(text_node).is_empty(),
                "text run of {host_id} must be indexed"
            );
            let caret =
                content_editable_caret_rect_at(&tree, &mut fonts, &doc, host, text_node, 0, 1.0)
                    .unwrap_or_else(|| panic!("caret at {host_id} start"));
            let color = content_editable_caret_color(&tree, &doc, &styles, Some(host), caret);
            assert_eq!(color, expected, "caret color for {host_id}");
        };

        // The red run outside the positioned host sits at the same point;
        // color sampling must stay inside the host.
        check(
            r#"<!doctype html><body style="margin:0">
            <div id="out" style="position:absolute;top:0;left:0;color:#ff0000">xx</div>
            <span id="inline" contenteditable="true" style="position:absolute;top:0;left:0;color:#0000ff">xx</span>
            </body>"#,
            "inline",
            [0, 0, 255, 255],
        );
        // Flattened inline host: it has no layout node of its own. The inner
        // span's run is blue while the host's own inherited color is red, so
        // the sampled run color (not the host fallback) must win.
        check(
            r#"<!doctype html><body style="margin:0">
            <div style="color:#ff0000">outside</div>
            <div><span id="inline" contenteditable="true" style="color:#ff0000"><span style="color:#0000ff">xx</span></span></div>
            </body>"#,
            "inline",
            [0, 0, 255, 255],
        );
        // display:contents host is also flattened into the ancestor's box.
        check(
            r#"<!doctype html><body style="margin:0">
            <div id="inline" contenteditable="true" style="display:contents;color:#ff0000"><span style="color:#0000ff">xx</span></div>
            </body>"#,
            "inline",
            [0, 0, 255, 255],
        );
    }

    #[test]
    fn vertical_step_builds_geometry_once() {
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
        stats::reset();
        let step = content_editable_vertical_step(
            &tree,
            &mut fonts,
            &doc,
            host,
            first_text,
            0,
            1.0,
            true,
            None,
        )
        .expect("vertical step");
        assert!(step.1.is_some(), "movement between <br> lines resolves");
        assert_eq!(
            stats::run_index_builds(),
            1,
            "one Up/Down key press must build the host run index once"
        );
        assert_eq!(
            stats::context_builds(),
            1,
            "one Up/Down key press must build the host contexts once"
        );

        // Reusing one geometry serves caret + target without new builds.
        stats::reset();
        let geometry = ContentEditableGeometry::new(&tree, &doc, host);
        assert_eq!(stats::run_index_builds(), 1);
        let (caret, target) = geometry
            .vertical_step(&mut fonts, first_text, 0, 1.0, true, None)
            .expect("reused vertical step");
        assert!(target.is_some());
        let _ = geometry.caret_rect_at(&mut fonts, first_text, 0, 1.0);
        let _ = geometry.vertical_target_after_caret(&mut fonts, caret, 1.0, false, caret.x);
        assert_eq!(
            stats::run_index_builds(),
            1,
            "reusing ContentEditableGeometry must not repeat the tree walk"
        );
        assert_eq!(
            stats::context_builds(),
            1,
            "reusing ContentEditableGeometry must not rebuild contexts"
        );

        // A missing target (single line) still returns the caret.
        let doc = parse_html(
            r#"<!doctype html><body style="margin:0"><div id="ed" contenteditable="true" style="width:200px;font-size:16px;font-family:monospace;line-height:20px">single</div></body>"#,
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
        let tree = crate::build_layout_tree(crate::LayoutContext {
            doc: &doc,
            styles: &styles,
            fonts: &mut fonts,
            images: &images,
            viewport_w: 400.0,
            viewport_h: 300.0,
        });
        let host = doc.get_element_by_id("ed").unwrap();
        let text = doc.children(host).into_iter().next().unwrap();
        let (caret, target) =
            content_editable_vertical_step(&tree, &mut fonts, &doc, host, text, 0, 1.0, true, None)
                .expect("caret must survive a missing target");
        assert!(target.is_none());
        assert!(caret.x.is_finite());
    }

    #[test]
    fn pre_alignment_does_not_consume_line_break_as_leading_space() {
        use ferrum_css::{InteractionState, MediaViewport, compute_styles};
        use ferrum_html::parse_html;

        let doc = parse_html(
            r#"<!doctype html><body style="margin:0"><pre id="ed" contenteditable="true" style="width:300px;height:80px;font-size:20px;font-family:monospace;line-height:28px;margin:0;padding:0">a
 b</pre></body>"#,
        );
        let styles = compute_styles(
            &doc,
            &[],
            MediaViewport {
                width: 320.0,
                height: 120.0,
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
            viewport_w: 320.0,
            viewport_h: 120.0,
        });
        let host = doc.get_element_by_id("ed").unwrap();
        let text = first_text_node(&doc, host).expect("pre text node");
        assert_eq!(text_of(&doc, text), Some("a\n b"));

        // Layout creates runs "a" and " b"; the second run's window must start
        // at DOM offset 2 (after the preserved newline), not at offset 1.
        let runs = HostTextRuns::build(&tree, &doc, host);
        let node_runs = runs.runs(text);
        assert_eq!(node_runs.len(), 2, "pre text must produce two line runs");
        let (from, _) = run_window(&doc, text, node_runs, node_runs[1]);
        assert_eq!(
            from, 2,
            "second run window must start after the preserved line break"
        );
        let (_, start, end) = align_run_window(" b", "a\n b", 2);
        assert_eq!(
            (&"a\n b"[start..end], start, end),
            (" b", 2, 4),
            "leading space alignment must skip the preserved newline"
        );

        // Caret at DOM offset 2 sits at the line start (before the indentation).
        let caret_line_start = content_editable_caret_rect_at(
            &tree, &mut fonts, &doc, host, text, 2, 1.0,
        )
        .expect("caret at second line start");
        let caret_after_space = content_editable_caret_rect_at(
            &tree, &mut fonts, &doc, host, text, 3, 1.0,
        )
        .expect("caret after indentation");
        let caret_line_end = content_editable_caret_rect_at(
            &tree, &mut fonts, &doc, host, text, 4, 1.0,
        )
        .expect("caret at second line end");
        assert!(
            caret_line_start.y > tree.node_bounds[&host].y,
            "offset 2 must sit on the second line: {caret_line_start:?}"
        );
        assert!(
            (caret_line_start.y - caret_after_space.y).abs() < 0.01
                && (caret_line_start.y - caret_line_end.y).abs() < 0.01,
            "indented line offsets must share one line: {caret_line_start:?} {caret_after_space:?} {caret_line_end:?}"
        );
        assert!(
            caret_line_start.x < caret_after_space.x - 1.0
                && caret_after_space.x < caret_line_end.x - 1.0,
            "offset 2 must sit left of the indentation: {caret_line_start:?} {caret_after_space:?} {caret_line_end:?}"
        );

        // Round-trip: clicking at the line start returns DOM offset 2.
        let hit = content_editable_offset(
            &tree,
            &mut fonts,
            &doc,
            host,
            (caret_line_start.x, caret_line_start.y + caret_line_start.height * 0.5),
            1.0,
        )
        .expect("hit test at the second line start");
        assert_eq!(
            hit,
            (text, 2),
            "click at the indented line start must map to DOM offset 2"
        );
    }

    #[test]
    fn slotted_editing_host_runs_are_indexed_through_slot_ancestors() {
        use ferrum_css::{InteractionState, MediaViewport, compute_styles};
        use ferrum_html::{Namespace, ShadowRoot, parse_html};

        let mut doc = parse_html(
            r#"<!doctype html><body style="margin:0"><div id="host" style="width:320px"></div></body>"#,
        );
        let host = doc.get_element_by_id("host").unwrap();
        // Light-DOM editing host distributed into a slot beneath a shadow wrapper.
        let ed = doc.create_element(
            "span",
            Namespace::Html,
            vec![("id".into(), "ed".into()), ("contenteditable".into(), "true".into())],
        );
        let text = doc.create_text("ab cd");
        doc.append_child(ed, text);
        doc.append_child(host, ed);

        let shadow = doc
            .attach_shadow(ShadowRoot {
                host,
                closed: false,
                delegates_focus: false,
                manual: false,
                clonable: false,
                serializable: false,
                declarative: false,
            })
            .expect("shadow root");
        let section = doc.create_element(
            "section",
            Namespace::Html,
            vec![("style".into(), "display:block;font-size:20px;font-family:monospace;line-height:28px;width:300px;height:40px".into())],
        );
        let slot = doc.create_element("slot", Namespace::Html, Vec::new());
        doc.append_child(section, slot);
        doc.append_child(shadow, section);
        assert_eq!(doc.assigned_slot(ed), Some(slot), "host must be distributed into the slot");

        let styles = compute_styles(
            &doc,
            &[],
            MediaViewport {
                width: 340.0,
                height: 120.0,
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
            viewport_w: 340.0,
            viewport_h: 120.0,
        });

        let runs = HostTextRuns::build(&tree, &doc, ed);
        assert!(
            !runs.runs(text).is_empty(),
            "slotted editing host run must be indexed through its slot and wrapper ancestors"
        );

        let caret_second_word = content_editable_caret_rect_at(
            &tree, &mut fonts, &doc, ed, text, 3, 1.0,
        )
        .expect("caret at the second word");
        let hit = content_editable_offset(
            &tree,
            &mut fonts,
            &doc,
            ed,
            (
                caret_second_word.x,
                caret_second_word.y + caret_second_word.height * 0.5,
            ),
            1.0,
        )
        .expect("hit test inside the slotted editing host");
        assert_eq!(
            hit,
            (text, 3),
            "clicking the second word of a slotted host must return DOM offset 3"
        );
    }

    #[test]
    fn caret_host_climbs_through_slot_and_shadow_wrapper() {
        use ferrum_html::{Namespace, ShadowRoot, parse_html};

        let mut doc = parse_html(
            r#"<!doctype html><body style="margin:0"><div id="host"></div></body>"#,
        );
        let host = doc.get_element_by_id("host").unwrap();
        let shadow = doc
            .attach_shadow(ShadowRoot {
                host,
                closed: false,
                delegates_focus: false,
                manual: false,
                clonable: false,
                serializable: false,
                declarative: false,
            })
            .expect("shadow root");
        let wrapper = doc.create_element(
            "section",
            Namespace::Html,
            vec![("contenteditable".into(), "true".into())],
        );
        let slot = doc.create_element("slot", Namespace::Html, Vec::new());
        doc.append_child(wrapper, slot);
        doc.append_child(shadow, wrapper);
        let editor = doc.create_element("p", Namespace::Html, vec![("id".into(), "ed".into())]);
        let text = doc.create_text("abc");
        doc.append_child(editor, text);
        doc.append_child(host, editor);

        assert_eq!(doc.assigned_slot(editor), Some(slot));
        assert_eq!(caret_host(&doc, text), Some(wrapper));
        assert!(editable_at(&doc, wrapper, text));

        // An explicit contenteditable="false" island stops the climb even
        // when it sits in the light DOM and is distributed through the slot.
        let island = doc.create_element(
            "span",
            Namespace::Html,
            vec![("contenteditable".into(), "false".into())],
        );
        let island_text = doc.create_text("x");
        doc.append_child(island, island_text);
        doc.append_child(editor, island);
        assert_eq!(caret_host(&doc, island_text), None);
        assert_eq!(caret_host(&doc, text), Some(wrapper));

        // plaintext-only still resolves as an editing host in the light DOM
        // (outside the host's shadow slot, which belongs to the editable wrapper).
        let plain = doc.create_element(
            "div",
            Namespace::Html,
            vec![("contenteditable".into(), "plaintext-only".into())],
        );
        let plain_text = doc.create_text("p");
        doc.append_child(plain, plain_text);
        doc.append_child(doc.body().unwrap(), plain);
        assert_eq!(caret_host(&doc, plain_text), Some(plain));

        // Form controls are never hosts, even when distributed through a slot.
        let input = doc.create_element("input", Namespace::Html, Vec::new());
        doc.append_child(host, input);
        assert_eq!(doc.assigned_slot(input), Some(slot));
        assert_eq!(caret_host(&doc, input), None);
        // A plain element inside the slotted editor still reaches the wrapper
        // through the slot and the wrapper's own contenteditable state.
        let plain_inner = doc.create_element("b", Namespace::Html, Vec::new());
        let plain_inner_text = doc.create_text("b");
        doc.append_child(plain_inner, plain_inner_text);
        doc.append_child(editor, plain_inner);
        assert_eq!(caret_host(&doc, plain_inner_text), Some(wrapper));
        // A light-DOM editor distributed into a slot under the editable
        // wrapper has that wrapper as its outermost editing host.
        let light_host = doc.create_element(
            "div",
            Namespace::Html,
            vec![("id".into(), "light".into()), ("contenteditable".into(), "true".into())],
        );
        let light_text = doc.create_text("l");
        doc.append_child(light_host, light_text);
        doc.append_child(host, light_host);
        assert_eq!(caret_host(&doc, light_text), Some(wrapper));
    }
}
