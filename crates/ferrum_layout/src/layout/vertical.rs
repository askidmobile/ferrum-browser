//! Vertical writing modes (`writing-mode: vertical-rl | vertical-lr`):
//! block children stack along the block axis (right-to-left or left-to-right)
//! and inline content forms vertical columns laid out top-to-bottom.
//! `text-orientation` selects upright clusters versus 90° clockwise glyphs.
use super::*;
use std::collections::{HashMap, HashSet};

enum VAtom {
    Word {
        text_node: NodeId,
        style_node: NodeId,
        style: ComputedStyle,
        text: String,
        advance: f32,
        leading_space: f32,
        break_before: bool,
        upright: bool,
        inline_bg: Option<[u8; 4]>,
    },
    LineBreak,
    Anchor(InlineAnchor),
    Atomic {
        node: LayoutNode,
        width: f32,
        advance: f32,
    },
}

enum VPlacedKind {
    Word {
        text_node: NodeId,
        style_node: NodeId,
        style: ComputedStyle,
        text: String,
        advance: f32,
        upright: bool,
        inline_bg: Option<[u8; 4]>,
        space_before: bool,
    },
    Atomic {
        node: LayoutNode,
        width: f32,
    },
}

struct VPlaced {
    y_rel: f32,
    kind: VPlacedKind,
}

fn is_strong_rtl_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0590..=0x08FF
            | 0x200F
            | 0xFB1D..=0xFDFF
            | 0xFE70..=0xFEFF
            | 0x10800..=0x10FFF
            | 0x1E800..=0x1EFFF
    )
}

fn word_strong_dir(text: &str) -> Option<u8> {
    for ch in text.chars() {
        if is_strong_rtl_char(ch) {
            return Some(1);
        }
        if ch.is_alphabetic() {
            return Some(2);
        }
    }
    None
}

fn is_vertical_upright_char(ch: char) -> bool {
    is_cjk_breakable(ch)
        || matches!(
            ch as u32,
            0x3000..=0x303F | 0xFE30..=0xFE4F | 0xFF00..=0xFFEF
        )
}

fn cluster_is_upright(style: &ComputedStyle, ch: char) -> bool {
    if style.writing_mode.is_sideways() {
        return false;
    }
    match style.text_orientation {
        TextOrientation::Upright => true,
        TextOrientation::Sideways => false,
        TextOrientation::Mixed => is_vertical_upright_char(ch),
    }
}

/// Splits a word into runs that share an orientation (upright vs rotated) and
/// returns each run's vertical inline advance.
fn split_orientation_segments(
    fonts: &mut FontSystem,
    text: &str,
    style: &ComputedStyle,
) -> Vec<(String, bool, f32)> {
    let bounds: Vec<usize> = ferrum_render::text::grapheme_boundaries(text).collect();
    if bounds.len() < 2 {
        let upright = text
            .chars()
            .next()
            .is_some_and(|ch| cluster_is_upright(style, ch));
        let advance = if upright {
            (style.font_size + style.letter_spacing).max(0.0)
        } else {
            fonts.measure_style(text, style)
        };
        return vec![(text.to_owned(), upright, advance)];
    }
    let mut clusters: Vec<(usize, usize, bool)> = Vec::with_capacity(bounds.len() - 1);
    for w in bounds.windows(2) {
        let cluster = &text[w[0]..w[1]];
        let upright = cluster
            .chars()
            .next()
            .is_some_and(|ch| cluster_is_upright(style, ch));
        clusters.push((w[0], w[1], upright));
    }
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < clusters.len() {
        let upright = clusters[i].2;
        let start = clusters[i].0;
        let mut j = i + 1;
        while j < clusters.len() && clusters[j].2 == upright {
            j += 1;
        }
        let end = clusters[j - 1].1;
        let segment = &text[start..end];
        let advance = if upright {
            (j - i) as f32 * (style.font_size + style.letter_spacing).max(0.0)
        } else {
            fonts.measure_style(segment, style)
        };
        out.push((segment.to_owned(), upright, advance));
        i = j;
    }
    out
}

fn convert_atoms(fonts: &mut FontSystem, atoms: Vec<InlineAtom>) -> Vec<VAtom> {
    let mut out = Vec::with_capacity(atoms.len());
    for atom in atoms {
        match atom {
            InlineAtom::LineBreak => out.push(VAtom::LineBreak),
            InlineAtom::Anchor(anchor) => out.push(VAtom::Anchor(anchor)),
            InlineAtom::AtomicBox { node, .. } => {
                let mb = node.dims.margin_box();
                out.push(VAtom::Atomic {
                    node,
                    width: mb.width,
                    advance: mb.height,
                });
            }
            InlineAtom::Word {
                text_node,
                style_node,
                style,
                text,
                leading_space,
                break_before,
                inline_bg,
                ..
            } => {
                if text.is_empty() {
                    out.push(VAtom::Word {
                        text_node,
                        style_node,
                        style,
                        text,
                        advance: 0.0,
                        leading_space,
                        break_before: false,
                        upright: false,
                        inline_bg,
                    });
                    continue;
                }
                let segments = split_orientation_segments(fonts, &text, &style);
                for (index, (segment, upright, advance)) in segments.into_iter().enumerate() {
                    out.push(VAtom::Word {
                        text_node,
                        style_node,
                        style: style.clone(),
                        text: segment,
                        advance,
                        leading_space: if index == 0 { leading_space } else { 0.0 },
                        break_before: index == 0 && break_before,
                        upright,
                        inline_bg,
                    });
                }
            }
        }
    }
    out
}

fn layout_vertical_atoms(
    ctx: &mut LayoutSession<'_, '_>,
    parent: &mut LayoutNode,
    atoms: Vec<InlineAtom>,
    content: Rect,
    cursor_x: f32,
    limit: Option<f32>,
    columns: Option<multicol::Columns>,
) -> (f32, f32) {
    let parent_style = parent.style.clone();
    let inline_rtl = parent_style.direction_rtl
        ^ matches!(parent_style.writing_mode, ferrum_css::WritingMode::SidewaysLr);
    let align = parent_style.text_align.physical(inline_rtl);
    let wrap_limit = columns.map(|c| c.width).or(limit);
    let vatoms = convert_atoms(ctx.fonts, atoms);
    let no_soft_wrap = |ws: WhiteSpace| matches!(ws, WhiteSpace::Nowrap | WhiteSpace::Pre);
    let mut group_widths = vec![0.0f32; vatoms.len()];
    let mut gi = 0usize;
    while gi < vatoms.len() {
        match &vatoms[gi] {
            VAtom::Anchor(_) | VAtom::LineBreak | VAtom::Atomic { .. } => {
                gi += 1;
                continue;
            }
            VAtom::Word { text, .. } if text.is_empty() => {
                gi += 1;
                continue;
            }
            _ => {}
        }
        let mut total = 0.0f32;
        let mut pending = 0.0f32;
        let mut first = true;
        let mut gj = gi;
        while gj < vatoms.len() {
            match &vatoms[gj] {
                VAtom::Anchor(_) => gj += 1,
                VAtom::LineBreak | VAtom::Atomic { .. } => break,
                VAtom::Word {
                    text,
                    advance,
                    leading_space,
                    style,
                    break_before,
                    ..
                } => {
                    if text.is_empty() {
                        if !no_soft_wrap(style.white_space) {
                            break;
                        }
                        pending = pending.max(*leading_space + *advance);
                        gj += 1;
                        continue;
                    }
                    if !first && *break_before {
                        break;
                    }
                    if first {
                        total = *advance;
                        first = false;
                    } else {
                        total += pending.max(*leading_space) + *advance;
                    }
                    pending = 0.0;
                    gj += 1;
                }
            }
        }
        group_widths[gi] = total;
        gi = if gj > gi { gj } else { gi + 1 };
    }

    let line_height = parent_style.line_height;
    let thickness = if line_height.is_finite() && line_height > 0.0 {
        line_height
    } else {
        (parent_style.font_size * 1.2).max(1.0)
    };
    struct VLine {
        items: Vec<VPlaced>,
        inline_len: f32,
        thickness: f32,
        y_origin: f32,
        x_col: f32,
    }
    let mut lines: Vec<VLine> = Vec::new();
    let mut current: Vec<VPlaced> = Vec::new();
    let mut col_len = 0.0f32;
    let mut col_thickness = thickness;
    let mut pending_space = 0.0f32;
    let mut pending_space_wrappable = false;
    // (anchor, line_idx, item_idx, pen, lead_gap, follows_content)
    let mut anchors: Vec<(InlineAnchor, usize, usize, f32, f32, bool)> = Vec::new();
    for i in 0..vatoms.len() {
        match &vatoms[i] {
            VAtom::Anchor(anchor) => {
                let mut lead_gap = 0.0f32;
                if !current.is_empty() {
                    let prev_is_nowrap = current.last().is_some_and(|p| match &p.kind {
                        VPlacedKind::Word { style: ps, .. } => no_soft_wrap(ps.white_space),
                        VPlacedKind::Atomic { .. } => false,
                    });
                    let prev_is_atomic = current
                        .last()
                        .is_some_and(|p| matches!(&p.kind, VPlacedKind::Atomic { .. }));
                    for (j, next) in vatoms[i + 1..].iter().enumerate() {
                        let next_idx = i + 1 + j;
                        match next {
                            VAtom::Anchor(_) => continue,
                            VAtom::Word {
                                text,
                                style,
                                leading_space,
                                advance,
                                break_before,
                                ..
                            } if !text.is_empty() => {
                                let sp = pending_space.max(*leading_space);
                                let can_break =
                                    pending_space_wrappable || *break_before || prev_is_atomic;
                                let no_break = !pending_space_wrappable
                                    && no_soft_wrap(style.white_space)
                                    && prev_is_nowrap;
                                let gw = group_widths[next_idx].max(*advance);
                                let wraps = can_break
                                    && !no_break
                                    && wrap_limit.is_some_and(|lim| col_len + sp + gw > lim + 0.5);
                                if !wraps {
                                    lead_gap = sp;
                                }
                                break;
                            }
                            _ => break,
                        }
                    }
                }
                anchors.push((
                    *anchor,
                    lines.len(),
                    current.len(),
                    col_len,
                    lead_gap,
                    !current.is_empty(),
                ));
            }
            VAtom::LineBreak => {
                lines.push(VLine {
                    items: std::mem::take(&mut current),
                    inline_len: col_len,
                    thickness: col_thickness,
                    y_origin: content.y,
                    x_col: content.x,
                });
                col_len = 0.0;
                col_thickness = thickness;
                pending_space = 0.0;
                pending_space_wrappable = false;
            }
            VAtom::Word {
                text_node,
                style_node,
                style,
                text,
                advance,
                leading_space,
                break_before,
                upright,
                inline_bg,
            } => {
                if text.is_empty() {
                    if !current.is_empty() {
                        pending_space = pending_space.max(*leading_space);
                        if !no_soft_wrap(style.white_space) {
                            pending_space_wrappable = true;
                        }
                    }
                    continue;
                }
                let prev_is_nowrap = current.last().is_some_and(|p| match &p.kind {
                    VPlacedKind::Word { style: ps, .. } => no_soft_wrap(ps.white_space),
                    VPlacedKind::Atomic { .. } => false,
                });
                let prev_is_atomic = current
                    .last()
                    .is_some_and(|p| matches!(&p.kind, VPlacedKind::Atomic { .. }));
                let can_break_before = pending_space_wrappable || *break_before || prev_is_atomic;
                let no_break_before =
                    !pending_space_wrappable && no_soft_wrap(style.white_space) && prev_is_nowrap;
                let sp = if current.is_empty() {
                    0.0
                } else {
                    pending_space.max(*leading_space)
                };
                let gw = group_widths[i].max(*advance);
                if can_break_before
                    && !no_break_before
                    && !current.is_empty()
                    && wrap_limit.is_some_and(|lim| col_len + sp + gw > lim + 0.5)
                {
                    lines.push(VLine {
                        items: std::mem::take(&mut current),
                        inline_len: col_len,
                        thickness: col_thickness,
                        y_origin: content.y,
                        x_col: content.x,
                    });
                    col_len = 0.0;
                    col_thickness = thickness;
                }
                let sp = if current.is_empty() {
                    0.0
                } else {
                    pending_space.max(*leading_space)
                };
                let y_rel = col_len + sp;
                current.push(VPlaced {
                    y_rel,
                    kind: VPlacedKind::Word {
                        text_node: *text_node,
                        style_node: *style_node,
                        style: style.clone(),
                        text: text.clone(),
                        advance: *advance,
                        upright: *upright,
                        inline_bg: *inline_bg,
                        space_before: sp > 0.0,
                    },
                });
                col_len = y_rel + *advance;
                pending_space = 0.0;
                pending_space_wrappable = false;
            }
            VAtom::Atomic {
                node,
                width,
                advance,
            } => {
                if !current.is_empty()
                    && wrap_limit.is_some_and(|lim| col_len + *advance > lim + 0.5)
                {
                    lines.push(VLine {
                        items: std::mem::take(&mut current),
                        inline_len: col_len,
                        thickness: col_thickness,
                        y_origin: content.y,
                        x_col: content.x,
                    });
                    col_len = 0.0;
                    col_thickness = thickness;
                }
                let y_rel = col_len;
                current.push(VPlaced {
                    y_rel,
                    kind: VPlacedKind::Atomic {
                        node: node.clone(),
                        width: *width,
                    },
                });
                col_len = y_rel + *advance;
                col_thickness = col_thickness.max(*width);
                pending_space = 0.0;
                pending_space_wrappable = false;
            }
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(VLine {
            items: current,
            inline_len: col_len,
            thickness: col_thickness,
            y_origin: content.y,
            x_col: content.x,
        });
    }

    let block_rtl = parent_style.writing_mode.block_rtl();
    let fragmented = columns.filter(|_| !lines.is_empty()).map(|cols| {
        let thicks: Vec<f32> = lines.iter().map(|l| l.thickness).collect();
        let (locations, _) = cols.distribute(&thicks);
        for (line, frag) in lines.iter_mut().zip(&locations) {
            line.y_origin = content.y + frag.x;
            line.x_col = if block_rtl {
                cursor_x - frag.y - line.thickness
            } else {
                cursor_x + frag.y
            };
        }
        locations
    });
    let mut used_block = 0.0f32;
    if let Some(places) = &fragmented {
        for (frag, line) in places.iter().zip(&lines) {
            used_block = used_block.max(frag.y + line.thickness);
        }
    } else {
        for line in &mut lines {
            line.y_origin = content.y;
            line.x_col = if block_rtl {
                cursor_x - line.thickness - used_block
            } else {
                cursor_x + used_block
            };
            used_block += line.thickness;
        }
    }

    let mut max_len = 0.0f32;
    for line in &lines {
        max_len = max_len.max(line.inline_len);
    }
    let avail_len = columns.map(|c| c.width).or(limit).unwrap_or(max_len);
    let align_offset = |len: f32| match align {
        ferrum_css::TextAlign::Center => ((avail_len - len) * 0.5).max(0.0),
        ferrum_css::TextAlign::Right => (avail_len - len).max(0.0),
        _ => 0.0,
    };

    let bidi_rtl = parent_style.direction_rtl
        && !matches!(parent_style.writing_mode, ferrum_css::WritingMode::SidewaysLr);
    let mut line_levels: Vec<Vec<u8>> = Vec::with_capacity(lines.len());
    for line in &lines {
        let y_base = line.y_origin + align_offset(line.inline_len);
        let y_end = y_base + line.inline_len;
        let levels: Vec<u8> = if inline_rtl && bidi_rtl {
            let mut raw: Vec<Option<u8>> = line
                .items
                .iter()
                .map(|p| match &p.kind {
                    VPlacedKind::Word { text, .. } => word_strong_dir(text),
                    VPlacedKind::Atomic { .. } => None,
                })
                .collect();
            let mut i = 0;
            while i < raw.len() {
                if raw[i].is_some() {
                    i += 1;
                    continue;
                }
                let prev = if i > 0 { raw[i - 1].unwrap_or(1) } else { 1 };
                let mut j = i + 1;
                while j < raw.len() && raw[j].is_none() {
                    j += 1;
                }
                let next = if j < raw.len() { raw[j].unwrap_or(1) } else { 1 };
                let resolved = if prev == 2 && next == 2 { 2 } else { 1 };
                for slot in &mut raw[i..j] {
                    *slot = Some(resolved);
                }
                i = j;
            }
            raw.into_iter().map(|v| v.unwrap_or(1)).collect()
        } else {
            Vec::new()
        };
        let mut tops: Vec<f32> = Vec::with_capacity(line.items.len());
        for placed in &line.items {
            let item_len = match &placed.kind {
                VPlacedKind::Word { advance, .. } => *advance,
                VPlacedKind::Atomic { node, .. } => node.dims.margin_box().height,
            };
            let top = if inline_rtl {
                y_end - placed.y_rel - item_len
            } else {
                y_base + placed.y_rel
            };
            tops.push(top);
        }
        if inline_rtl && bidi_rtl {
            let mut i = 0;
            while i < levels.len() {
                if levels[i] != 2 {
                    i += 1;
                    continue;
                }
                let lo = i;
                while i < levels.len() && levels[i] == 2 {
                    i += 1;
                }
                let hi = i;
                let last_len = match &line.items[hi - 1].kind {
                    VPlacedKind::Word { advance, .. } => *advance,
                    VPlacedKind::Atomic { node, .. } => node.dims.margin_box().height,
                };
                let rel0 = line.items[lo].y_rel;
                let span_start = y_end - (line.items[hi - 1].y_rel + last_len);
                for k in lo..hi {
                    tops[k] = span_start + (line.items[k].y_rel - rel0);
                }
            }
        }
        line_levels.push(levels);
        for (placed, top) in line.items.iter().zip(tops) {
            match &placed.kind {
                VPlacedKind::Word {
                    text_node,
                    style_node,
                    style,
                    text,
                    advance,
                    upright,
                    inline_bg,
                    space_before,
                } => {
                    parent.text_runs.push(TextRun {
                        text_node: *text_node,
                        style_node: *style_node,
                        style: style.clone(),
                        rect: Rect {
                            x: line.x_col,
                            y: top,
                            width: line.thickness,
                            height: *advance,
                        },
                        baseline_y: top,
                        text: text.clone(),
                        logical_text: None,
                        inline_bg: *inline_bg,
                        space_before: *space_before,
                        has_typographic_pseudo: false,
                        vertical: true,
                        vertical_rotated: !*upright,
                        vertical_ccw: !*upright
                            && matches!(
                                parent_style.writing_mode,
                                ferrum_css::WritingMode::SidewaysLr
                            ),
                    });
                }
                VPlacedKind::Atomic { node, width } => {
                    let mut cloned = node.clone();
                    let mb = cloned.dims.margin_box();
                    let target_x = line.x_col + ((line.thickness - *width) * 0.5).max(0.0);
                    cloned.translate_subtree(target_x - mb.x, top - mb.y);
                    parent.children.push(cloned);
                }
            }
        }
    }

    let mut bounds_starts: HashMap<NodeId, (f32, f32)> = HashMap::new();
    let mut starts: HashMap<NodeId, usize> = HashMap::new();
    for (anchor, line_idx, item_idx, pen, lead_gap, follows_content) in anchors {
        let line = lines.get(line_idx);
        let x_col = line.map_or(content.x, |l| l.x_col);
        let y_origin = line.map_or(content.y, |l| l.y_origin);
        let line_len = line.map_or(0.0, |l| l.inline_len);
        let line_thick = line.map_or(thickness, |l| l.thickness);
        let line_top = y_origin + align_offset(line_len) - content.y;
        let is_ltr_slice = bidi_rtl
            && line_levels.get(line_idx).is_some_and(|lvls| {
                if item_idx < lvls.len() {
                    lvls[item_idx] == 2
                } else {
                    lvls.last().copied() == Some(2)
                }
            });
        let anchor_rtl = inline_rtl && !is_ltr_slice;
        let y_rel_abs = if anchor_rtl {
            line_top + line_len - pen - lead_gap
        } else {
            line_top + pen + lead_gap
        };
        let y_abs = content.y + y_rel_abs;
        match anchor {
            InlineAnchor::Empty(id) => {
                let mut item = LayoutNode::new(
                    Some(id),
                    ctx.styles.get(&id).cloned().unwrap_or_default(),
                );
                item.dims.content = Rect {
                    x: x_col,
                    y: y_abs,
                    width: line_thick,
                    height: 0.0,
                };
                parent.children.push(item);
            }
            InlineAnchor::Positioned(id) => {
                ctx.static_positions.insert(
                    id,
                    StaticPosition {
                        x: x_col - content.x,
                        y: y_rel_abs,
                    },
                );
            }
            InlineAnchor::BoundsStart(id) => {
                bounds_starts.insert(id, (x_col, y_abs));
            }
            InlineAnchor::BoundsEnd(id) => {
                if let Some((start_x, start_y)) = bounds_starts.remove(&id) {
                    let rect_x = start_x.min(x_col);
                    let rect_y = start_y.min(y_abs);
                    let columns_spanned = (x_col - start_x).abs() > 0.5;
                    let rect_width = (start_x.max(x_col) - rect_x) + line_thick;
                    let rect_height = if columns_spanned {
                        (content.y + max_len - rect_y).max(line_thick)
                    } else {
                        (y_abs - start_y).abs().max(line_thick)
                    };
                    parent.inline_boxes.push((
                        id,
                        Rect {
                            x: rect_x - content.x,
                            y: rect_y - content.y,
                            width: rect_width,
                            height: rect_height,
                        },
                    ));
                }
            }
            InlineAnchor::Start(id) => {
                starts.insert(id, line_idx);
                let (span_y, span_h) = if anchor_rtl {
                    (line_top, (y_rel_abs - line_top).max(0.0))
                } else {
                    (y_rel_abs, (line_len - pen - lead_gap).max(0.0))
                };
                ctx.inline_containers.insert(
                    id,
                    Rect {
                        x: x_col - content.x,
                        y: span_y,
                        width: line_thick,
                        height: span_h,
                    },
                );
            }
            InlineAnchor::End(id) => {
                let start_line = starts.remove(&id);
                if let Some(places) = &fragmented
                    && let Some(first) = start_line
                    && first < places.len()
                {
                    let trailing_break = !follows_content && line_idx > first;
                    let last = (line_idx - usize::from(trailing_break)).min(places.len() - 1);
                    if places[first].column != places[last].column
                        && places[last].column - places[first].column < 1000
                        && ctx.fragment_count < 32768
                    {
                        let start = ctx.inline_containers[&id];
                        let end = &lines[last];
                        let end_top = align_offset(end.inline_len);
                        let (top, bottom) = if inline_rtl {
                            (end_top, start.bottom() - places[first].x)
                        } else {
                            let end_pen = if trailing_break {
                                end.inline_len
                            } else {
                                pen.min(end.inline_len)
                            };
                            (start.y - places[first].x, end_top + end_pen)
                        };
                        let mut pieces = Vec::new();
                        let mut k = first;
                        while k <= last {
                            let begin = k;
                            while k < last && places[k + 1].column == places[begin].column {
                                k += 1;
                            }
                            let mut min_x = f32::INFINITY;
                            let mut max_x = f32::NEG_INFINITY;
                            for ln_item in &lines[begin..=k] {
                                min_x = min_x.min(ln_item.x_col);
                                max_x = max_x.max(ln_item.x_col + ln_item.thickness);
                            }
                            pieces.push(Rect {
                                x: min_x - content.x,
                                y: top + places[begin].x,
                                width: (max_x - min_x).max(0.0),
                                height: (bottom - top).max(0.0),
                            });
                            k += 1;
                        }
                        ctx.inline_containers.insert(id, pieces[0]);
                        ctx.fragment_count += pieces.len();
                        ctx.inline_pieces.insert(id, pieces);
                        continue;
                    }
                }
                if let Some(rect) = ctx.inline_containers.get_mut(&id) {
                    if let Some(first) = start_line
                        && first == line_idx
                    {
                        if anchor_rtl {
                            let bottom = rect.bottom();
                            rect.y = y_rel_abs.min(bottom);
                            rect.height = (bottom - y_rel_abs).max(0.0);
                        } else {
                            rect.height = (y_rel_abs - rect.y).max(0.0);
                        }
                    } else if let Some(first) = start_line
                        && first < lines.len()
                    {
                        let mut min_x = f32::INFINITY;
                        let mut max_x = f32::NEG_INFINITY;
                        for ln_item in &lines[first..=line_idx.min(lines.len() - 1)] {
                            min_x = min_x.min(ln_item.x_col);
                            max_x = max_x.max(ln_item.x_col + ln_item.thickness);
                        }
                        rect.x = min_x - content.x;
                        rect.width = (max_x - min_x).max(0.0);
                        rect.y = 0.0;
                        rect.height = max_len;
                    }
                }
            }
        }
    }
    let used_inline = if let Some(cols) = columns {
        cols.count as f32 * cols.step
    } else {
        max_len
    };
    (used_inline, used_block)
}

fn layout_vertical_inline_batch(
    ctx: &mut LayoutSession<'_, '_>,
    parent: &mut LayoutNode,
    items: &[FlowItem],
    pos_cb: Rect,
    cursor_x: f32,
    limit: Option<f32>,
    columns: Option<multicol::Columns>,
) -> (f32, f32) {
    if items.is_empty() {
        return (0.0, 0.0);
    }
    let parent_style = parent.style.clone();
    let parent_dom = parent.dom_node.unwrap_or(NodeId(0));
    let mut atoms = Vec::new();
    collect_inline_atoms(
        ctx,
        items,
        parent_dom,
        &parent_style,
        0.0,
        None,
        parent.dims.content.width,
        pos_cb,
        0,
        &mut atoms,
    );
    if atoms.is_empty() {
        return (0.0, 0.0);
    }
    let content = parent.dims.content;
    layout_vertical_atoms(ctx, parent, atoms, content, cursor_x, limit, columns)
}

fn collect_dom_ids(node: &LayoutNode, out: &mut HashSet<NodeId>) {
    if let Some(id) = node.dom_node {
        out.insert(id);
    }
    for child in &node.children {
        collect_dom_ids(child, out);
    }
}

/// Lays out a vertical writing-mode block container's in-flow children:
/// block boxes stack along the horizontal block axis, while inline batches
/// become vertical columns.
pub(super) fn layout_vertical_block_children(
    ctx: &mut LayoutSession<'_, '_>,
    ln: &mut LayoutNode,
    pos_cb: Rect,
    cb_height_definite: bool,
) -> f32 {
    let Some(dom_id) = ln.dom_node else {
        return 0.0;
    };
    if ctx.depth >= 256 || ferrum_platform::stack_is_low() {
        return 0.0;
    }
    if ctx.update_pass {
        let stale_run_ids: Vec<NodeId> = ln.text_runs.iter().map(|r| r.text_node).collect();
        if let Some(cache) = ctx.text_cache.as_deref_mut() {
            cache.remove_entries(&stale_run_ids);
        }
        for &(id, _) in &ln.inline_boxes {
            ctx.prune_ids.push(id);
        }
    }
    let old_children = std::mem::take(&mut ln.children);
    ln.text_runs.clear();
    ln.inline_boxes.clear();
    ln.last_baseline = None;
    ln.self_collapsing = false;

    let cx = ln.dims.content.x;
    let cy = ln.dims.content.y;
    let cw = ln.dims.content.width;
    let block_rtl = ln.style.writing_mode.block_rtl();
    let avail_inline = if cb_height_definite && pos_cb.height > 0.0 {
        pos_cb.height
    } else {
        0.0
    };
    let columns = multicol::Columns::new_vertical(ln, avail_inline, cw);
    let limit = if let Some(cols) = columns {
        Some(cols.width)
    } else if cb_height_definite && pos_cb.height > 0.0 {
        Some(pos_cb.height)
    } else if ln.dom_node == Some(ctx.root_dom) {
        Some(ctx.viewport_h)
    } else {
        None
    };
    let mut raw_kids = Vec::new();
    collect_flow_items_ex(ctx.doc, ctx.styles, dom_id, 0, true, &mut raw_kids);
    let mut cursor = if block_rtl { cx + cw } else { cx };
    let mut max_inline = 0.0f32;
    let mut batch: Vec<FlowItem> = Vec::new();
    for item in raw_kids {
        match item {
            FlowItem::Pseudo { .. } => batch.push(item),
            FlowItem::Node(id) => {
                if matches!(&ctx.doc.nodes[id.0].kind, NodeKind::Text(_)) {
                    batch.push(item);
                    continue;
                }
                if !matches!(&ctx.doc.nodes[id.0].kind, NodeKind::Element(_)) {
                    continue;
                }
                let Some(mut cst) = ctx.styles.get(&id).cloned() else {
                    continue;
                };
                if cst.display == Display::None {
                    continue;
                }
                if is_inline_level_child(ctx.doc, ctx.styles, id) {
                    batch.push(item);
                    continue;
                }
                if !batch.is_empty() {
                    let items = std::mem::take(&mut batch);
                    let (used_inline, used_block) =
                        layout_vertical_inline_batch(ctx, ln, &items, pos_cb, cursor, limit, columns);
                    max_inline = max_inline.max(used_inline);
                    if block_rtl {
                        cursor -= used_block;
                    } else {
                        cursor += used_block;
                    }
                }
                if is_out_of_flow(&cst) {
                    ctx.static_positions.entry(id).or_insert(StaticPosition {
                        x: cursor - cx,
                        y: 0.0,
                    });
                    continue;
                }
                let used_disp = used_display(ctx.doc, id, &cst);
                if used_disp == Display::None {
                    continue;
                }
                if used_disp != cst.display {
                    cst.display = used_disp;
                }
                let mut cbox = LayoutNode::new(Some(id), cst.clone());
                cbox.is_fixed = cst.position == ferrum_css::Position::Fixed;
                layout_block_in_slot(ctx, &mut cbox, cx, cy, cw, cw, pos_cb);
                if cst.width.is_auto()
                    && cst.writing_mode.is_vertical()
                    && !matches!(
                        cst.display,
                        Display::Flex
                            | Display::Grid
                            | Display::Table
                            | Display::InlineFlex
                            | Display::InlineGrid
                            | Display::InlineTable
                    )
                {
                    let mut min_x = f32::INFINITY;
                    let mut max_x = f32::NEG_INFINITY;
                    for r in &cbox.text_runs {
                        min_x = min_x.min(r.rect.x);
                        max_x = max_x.max(r.rect.right());
                    }
                    for ch in &cbox.children {
                        let ch_mb = ch.dims.margin_box();
                        min_x = min_x.min(ch_mb.x);
                        max_x = max_x.max(ch_mb.right());
                    }
                    let used_block = if max_x > min_x { max_x - min_x } else { 0.0 };
                    let pad_bdr_h = cbox.dims.padding.horizontal() + cbox.dims.border.horizontal();
                    let mut used_w = used_block;
                    if let Some(mn) = cst.min_width.resolve(cw) {
                        let mn = if cst.box_sizing == BoxSizing::BorderBox {
                            (mn - pad_bdr_h).max(0.0)
                        } else {
                            mn
                        };
                        used_w = used_w.max(mn);
                    }
                    if let Some(mx) = cst.max_width.resolve(cw) {
                        let mx = if cst.box_sizing == BoxSizing::BorderBox {
                            (mx - pad_bdr_h).max(0.0)
                        } else {
                            mx
                        };
                        used_w = used_w.min(mx);
                    }
                    if max_x > min_x {
                        let shift_x = cbox.dims.content.x - min_x;
                        if shift_x.abs() > 0.01 {
                            for r in &mut cbox.text_runs {
                                r.rect.x += shift_x;
                            }
                            if let Some(tb) = &mut cbox.text_bounds {
                                tb.x += shift_x;
                            }
                            for ch in &mut cbox.children {
                                ch.translate_subtree(shift_x, 0.0);
                            }
                        }
                    }
                    cbox.dims.content.width = used_w;
                }
                let mb = cbox.dims.margin_box();
                let target_left = if block_rtl {
                    cursor - mb.width
                } else {
                    cursor
                };
                let inline_rtl = ln.style.direction_rtl
                    ^ matches!(ln.style.writing_mode, ferrum_css::WritingMode::SidewaysLr);
                let target_top = if inline_rtl && avail_inline > 0.0 {
                    cy + avail_inline - mb.height
                } else {
                    cy
                };
                cbox.translate_subtree(target_left - mb.x, target_top - mb.y);
                if block_rtl {
                    cursor -= mb.width;
                } else {
                    cursor += mb.width;
                }
                max_inline = max_inline.max(mb.height);
                ln.children.push(cbox);
            }
        }
    }
    if !batch.is_empty() {
        let (used_inline, _used_block) =
            layout_vertical_inline_batch(ctx, ln, &batch, pos_cb, cursor, limit, columns);
        max_inline = max_inline.max(used_inline);
    }
    if !old_children.is_empty() {
        let mut new_ids = HashSet::new();
        for child in &ln.children {
            collect_dom_ids(child, &mut new_ids);
        }
        for old in &old_children {
            if let Some(id) = old.dom_node {
                if !new_ids.contains(&id) {
                    collect_prune_ids(old, id, &mut ctx.prune_ids);
                }
            } else {
                collect_anon_prune_ids(old, &mut ctx.prune_ids);
            }
        }
    }
    max_inline
}
