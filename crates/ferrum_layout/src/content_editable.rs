//! Hit-testing and caret geometry for `contenteditable` editing hosts.

use crate::{LayoutNode, LayoutTree, Rect, TextRun};
use ferrum_html::{Document, NodeId, NodeKind};
use ferrum_render::FontSystem;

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

fn map_run_byte_to_dom(run: &str, dom: &str, byte: usize) -> usize {
    if run == dom {
        return byte.min(dom.len());
    }
    let byte = byte.min(run.len());
    if let Some(pos) = dom.find(run) {
        return (pos + byte).min(dom.len());
    }
    // Whitespace collapsing changed the run text. Walk both strings matching
    // characters and skipping collapsed whitespace in the DOM text.
    let mut ri = 0usize;
    let mut di = 0usize;
    while ri < byte && di < dom.len() {
        let Some(rch) = run[ri..].chars().next() else {
            break;
        };
        let mut pos = None;
        for (db, dch) in dom[di..].char_indices() {
            if dch == rch {
                pos = Some(di + db);
                break;
            }
            if !dch.is_whitespace() {
                break;
            }
        }
        match pos {
            Some(at) => {
                let dch = dom[at..].chars().next().unwrap_or('\0');
                di = at + dch.len_utf8();
                ri += rch.len_utf8();
            }
            None => {
                if rch.is_whitespace() {
                    ri += rch.len_utf8();
                    continue;
                }
                break;
            }
        }
    }
    di.min(dom.len())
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
    let dom_byte = map_run_byte_to_dom(text, dom_text, run_byte).min(dom_text.len());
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
    if runs.is_empty() {
        return None;
    }
    let dom_text = match doc.nodes.get(text_node.0).map(|n| &n.kind) {
        Some(NodeKind::Text(t)) => t.as_str(),
        _ => return None,
    };
    let mut cursor = 0usize;
    let mut fallback: Option<(&TextRun, usize)> = None;
    for run in &runs {
        let logical = run.logical_text.as_deref().unwrap_or(run.text.as_str());
        let found = dom_text[cursor.min(dom_text.len())..]
            .find(logical)
            .map(|i| cursor.min(dom_text.len()) + i)
            .or_else(|| dom_text.find(logical));
        let (start_byte, end_byte) = match found {
            Some(start) => (start, (start + logical.len()).min(dom_text.len())),
            None => (cursor.min(dom_text.len()), (cursor + logical.len()).min(dom_text.len())),
        };
        let start_u16 = dom_text[..start_byte].encode_utf16().count();
        let end_u16 = dom_text[..end_byte].encode_utf16().count();
        if utf16_offset >= start_u16 && utf16_offset <= end_u16 {
            let local = utf16_offset.saturating_sub(start_u16);
            return caret_in_run(fonts, run, local, zoom);
        }
        fallback = Some((run, if utf16_offset < start_u16 { 0 } else { end_u16.saturating_sub(start_u16) }));
        cursor = end_byte.max(cursor);
    }
    fallback.and_then(|(run, local)| caret_in_run(fonts, run, local, zoom))
}

fn caret_in_run(
    fonts: &mut FontSystem,
    run: &TextRun,
    local_u16: usize,
    zoom: f32,
) -> Option<Rect> {
    let byte = utf16_to_byte(&run.text, local_u16).min(run.text.len());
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

/// True when `node` is inside editable content of `host`: an explicit
/// `contenteditable="false"` (or empty) island resets editability.
fn editable_at(doc: &Document, host: NodeId, node: NodeId) -> bool {
    let mut cur = Some(node);
    for _ in 0..4096 {
        let Some(id) = cur else { return false };
        if id == host {
            return true;
        }
        if let Some(el) = doc.as_element(id)
            && let Some(v) = el.get_attr("contenteditable")
        {
            if v.eq_ignore_ascii_case("false") || v.is_empty() {
                return false;
            }
            if v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("plaintext-only") {
                return true;
            }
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

fn line_height_of(style: &ferrum_css::ComputedStyle) -> f32 {
    if style.line_height > 0.0 {
        style.line_height
    } else if style.font_size > 0.0 {
        style.font_size * 1.2
    } else {
        19.2
    }
}

#[derive(Clone)]
enum InlineEvent {
    Text(NodeId),
    Br,
}

#[derive(Default)]
struct ContextEvents {
    events: Vec<InlineEvent>,
    boundaries: std::collections::HashMap<(NodeId, usize), usize>,
}

fn collect_context_events(
    doc: &Document,
    host: NodeId,
    node: NodeId,
    skip: &std::collections::HashSet<NodeId>,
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
                if editable_at(doc, host, child) {
                    out.events.push(InlineEvent::Text(child));
                }
            }
            Some(NodeKind::Element(el)) => {
                if skipped_tag(&el.tag_name) || !editable_at(doc, host, child) {
                    continue;
                }
                if el.tag_name == "br" {
                    out.events.push(InlineEvent::Br);
                    continue;
                }
                collect_context_events(doc, host, child, skip, out);
            }
            _ => {}
        }
    }
    out.boundaries.insert((node, kids.len()), out.events.len());
}

fn node_runs_sorted<'a>(tree: &'a LayoutTree, text_node: NodeId) -> Vec<&'a TextRun> {
    let mut runs = Vec::new();
    collect_node_runs(&tree.root, text_node, &mut runs);
    runs.sort_by(|a, b| {
        a.rect
            .y
            .total_cmp(&b.rect.y)
            .then(a.rect.x.total_cmp(&b.rect.x))
    });
    runs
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
    dom: NodeId,
    layout: &'a LayoutNode,
    events: ContextEvents,
    lines: Vec<LineGeom<'a>>,
}

fn build_line_geometry<'a>(
    tree: &'a LayoutTree,
    doc: &Document,
    host: NodeId,
    _fonts: &mut FontSystem,
    _zoom: f32,
) -> Vec<ContextGeom<'a>> {
    let Some(host_layout) = find_layout_node(&tree.root, host) else {
        return Vec::new();
    };
    let mut candidates: Vec<&LayoutNode> = Vec::new();
    candidates.push(host_layout);
    for child in host_layout.children() {
        collect_line_contexts(child, host, doc, &mut candidates);
    }
    let mut out = Vec::new();
    for layout in candidates.iter().copied() {
        let Some(dom) = layout.dom_node else {
            continue;
        };
        if dom != host && !run_in_host(doc, dom, host) {
            continue;
        }
        if doc.as_element(dom).is_none() {
            continue;
        }
        let mut skip = std::collections::HashSet::new();
        for other in &candidates {
            if let Some(other_dom) = other.dom_node
                && other_dom != dom
                && run_in_host(doc, other_dom, dom)
            {
                skip.insert(other_dom);
            }
        }
        let mut events = ContextEvents::default();
        collect_context_events(doc, host, dom, &skip, &mut events);
        let has_child_contexts = doc.children(dom).iter().any(|c| skip.contains(c));
        if events.events.is_empty() && has_child_contexts {
            continue;
        }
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
            let mut seg_runs: Vec<&TextRun> = Vec::new();
            for &tn in segment.iter() {
                collect_node_runs(&tree.root, tn, &mut seg_runs);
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
        for event in events.events.clone() {
            match event {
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
        out.push(ContextGeom {
            dom,
            layout,
            events,
            lines,
        });
    }
    out
}

fn deepest_context_index(
    contexts: &[ContextGeom<'_>],
    doc: &Document,
    node: NodeId,
) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    for (idx, ctx) in contexts.iter().enumerate() {
        if !run_in_host(doc, node, ctx.dom) {
            continue;
        }
        let mut depth = 0usize;
        let mut cur = Some(node);
        let mut ok = false;
        for _ in 0..4096 {
            let Some(id) = cur else { break };
            if id == ctx.dom {
                ok = true;
                break;
            }
            depth += 1;
            cur = doc.nodes.get(id.0).and_then(|n| n.parent);
        }
        if ok && best.is_none_or(|(_, d)| depth < d) {
            best = Some((idx, depth));
        }
    }
    best.map(|(idx, _)| idx)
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
    tree: &LayoutTree,
    fonts: &mut FontSystem,
    doc: &Document,
    host: NodeId,
    node: NodeId,
    offset: usize,
    zoom: f32,
) -> Option<Rect> {
    let contexts = build_line_geometry(tree, doc, host, fonts, zoom);
    let ctx_idx = deepest_context_index(&contexts, doc, node)?;
    let ctx = &contexts[ctx_idx];
    let (pos, at_text) = context_point_events(ctx, doc, node, offset)?;
    let events = &ctx.events.events;
    let prev_idx = (0..pos).rev().find(|&idx| match events.get(idx) {
        Some(InlineEvent::Text(tn)) => !node_runs_sorted(tree, *tn).is_empty(),
        _ => false,
    });
    let prev_run = prev_idx.and_then(|pi| match events.get(pi) {
        Some(InlineEvent::Text(tn)) => node_runs_sorted(tree, *tn).last().copied(),
        _ => None,
    });
    let next_start = if at_text.is_some() { pos + 1 } else { pos };
    let next_idx = (next_start..events.len()).find(|&idx| match events.get(idx) {
        Some(InlineEvent::Text(tn)) => !node_runs_sorted(tree, *tn).is_empty(),
        _ => false,
    });
    let next_run = next_idx.and_then(|ni| match events.get(ni) {
        Some(InlineEvent::Text(tn)) => node_runs_sorted(tree, *tn).first().copied(),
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
    if let Some(rect) = content_editable_caret_rect(tree, fonts, doc, node, offset, zoom) {
        return Some(rect);
    }
    line_based_caret_rect(tree, fonts, doc, host, node, offset, zoom)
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
    let dom_byte = map_run_byte_to_dom(&run.text, dom_text, byte).min(dom_text.len());
    dom_text[..dom_byte].encode_utf16().count()
}

struct RowLine<'a> {
    runs: Vec<&'a TextRun>,
    anchor: Option<(NodeId, usize)>,
    x_start: f32,
    x_end: f32,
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
    let caret = content_editable_caret_rect_at(tree, fonts, doc, host, node, offset, zoom)?;
    let contexts = build_line_geometry(tree, doc, host, fonts, zoom);
    let mut lines: Vec<(f32, f32, RowLine<'_>)> = Vec::new();
    for ctx in &contexts {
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
    let mut rows: Vec<(f32, f32, Vec<RowLine<'_>>)> = Vec::new();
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
    let mut chosen: Option<&RowLine<'_>> = None;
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

/// Best-effort caret color for painting: the color of the text run on the
/// caret line, falling back to the focused element's computed `color`.
pub fn content_editable_caret_color(
    tree: &LayoutTree,
    styles: &std::collections::HashMap<NodeId, ferrum_css::ComputedStyle>,
    focused: Option<NodeId>,
    caret: Rect,
) -> [u8; 4] {
    fn visit(ln: &LayoutNode, caret: Rect, best: &mut Option<(f32, [u8; 4])>) {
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
            if best.is_none_or(|(s, _)| score < s) {
                *best = Some((score, run.style.color.to_rgba_array()));
            }
        }
        for child in ln.children() {
            visit(child, caret, best);
        }
    }
    let mut best = None;
    visit(&tree.root, caret, &mut best);
    if let Some((_, color)) = best {
        return color;
    }
    // Empty lines have no text run to sample: use the deepest laid-out box
    // that contains the caret, then the focused element's computed color.
    fn containing_color(
        ln: &LayoutNode,
        caret: Rect,
        depth: usize,
        best: &mut Option<(usize, [u8; 4])>,
    ) {
        let r = ln.dims.content;
        let inside = caret.x >= r.x - 1.0
            && caret.x <= r.right() + 1.0
            && caret.y + caret.height * 0.5 >= r.y - 1.0
            && caret.y + caret.height * 0.5 <= r.bottom() + 1.0;
        if inside && best.is_none_or(|(d, _)| depth >= d) {
            *best = Some((depth, ln.style.color.to_rgba_array()));
        }
        for child in ln.children() {
            containing_color(child, caret, depth + 1, best);
        }
    }
    let mut box_best = None;
    containing_color(&tree.root, caret, 0, &mut box_best);
    if let Some((_, color)) = box_best {
        return color;
    }
    if let Some(f) = focused
        && let Some(style) = styles.get(&f)
    {
        return style.color.to_rgba_array();
    }
    [30, 30, 30, 255]
}
