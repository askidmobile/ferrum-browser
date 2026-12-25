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
