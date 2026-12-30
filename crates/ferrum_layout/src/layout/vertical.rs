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
        advance: f32,
    },
}

struct VPlaced {
    y_rel: f32,
    kind: VPlacedKind,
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
    limit: Option<f32>,
) -> f32 {
    let parent_style = parent.style.clone();
    let vatoms = convert_atoms(ctx.fonts, atoms);
    let mut columns: Vec<Vec<VPlaced>> = Vec::new();
    let mut current: Vec<VPlaced> = Vec::new();
    let mut col_len = 0.0f32;
    let mut pending_space = 0.0f32;
    let mut anchors: Vec<(InlineAnchor, usize, f32, usize)> = Vec::new();
    for atom in vatoms {
        match atom {
            VAtom::Anchor(anchor) => {
                anchors.push((anchor, columns.len(), col_len, current.len()));
            }
            VAtom::LineBreak => {
                columns.push(std::mem::take(&mut current));
                col_len = 0.0;
                pending_space = 0.0;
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
                        pending_space = pending_space.max(leading_space);
                    }
                    continue;
                }
                let sp = if current.is_empty() {
                    0.0
                } else {
                    pending_space.max(leading_space)
                };
                if break_before
                    && !current.is_empty()
                    && limit.is_some_and(|lim| col_len + sp + advance > lim + 0.5)
                {
                    columns.push(std::mem::take(&mut current));
                    col_len = 0.0;
                    pending_space = 0.0;
                }
                let sp = if current.is_empty() {
                    0.0
                } else {
                    pending_space.max(leading_space)
                };
                let y_rel = col_len + sp;
                current.push(VPlaced {
                    y_rel,
                    kind: VPlacedKind::Word {
                        text_node,
                        style_node,
                        style,
                        text,
                        advance,
                        upright,
                        inline_bg,
                        space_before: sp > 0.0,
                    },
                });
                col_len = y_rel + advance;
                pending_space = 0.0;
            }
            VAtom::Atomic {
                node,
                width,
                advance,
            } => {
                if !current.is_empty()
                    && limit.is_some_and(|lim| col_len + advance > lim + 0.5)
                {
                    columns.push(std::mem::take(&mut current));
                    col_len = 0.0;
                    pending_space = 0.0;
                }
                let y_rel = col_len;
                current.push(VPlaced {
                    y_rel,
                    kind: VPlacedKind::Atomic {
                        node,
                        width,
                        advance,
                    },
                });
                col_len = y_rel + advance;
                pending_space = 0.0;
            }
        }
    }
    if !current.is_empty() || columns.is_empty() {
        columns.push(current);
    }
    let line_height = parent_style.line_height;
    let thickness = if line_height.is_finite() && line_height > 0.0 {
        line_height
    } else {
        (parent_style.font_size * 1.2).max(1.0)
    };
    let block_rtl = parent_style.writing_mode.block_rtl();
    let mut col_xs = Vec::with_capacity(columns.len());
    let mut offset = 0.0f32;
    for _ in &columns {
        let x_col = if block_rtl {
            content.x + content.width - thickness - offset
        } else {
            content.x + offset
        };
        col_xs.push(x_col);
        offset += thickness;
    }
    let mut max_len = 0.0f32;
    for (column_index, column) in columns.into_iter().enumerate() {
        let x_col = col_xs[column_index];
        for placed in column {
            match placed.kind {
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
                    let top = content.y + placed.y_rel;
                    max_len = max_len.max(placed.y_rel + advance);
                    parent.text_runs.push(TextRun {
                        text_node,
                        style_node,
                        style,
                        rect: Rect {
                            x: x_col,
                            y: top,
                            width: thickness,
                            height: advance,
                        },
                        baseline_y: top,
                        text,
                        logical_text: None,
                        inline_bg,
                        space_before,
                        has_typographic_pseudo: false,
                        vertical: true,
                        vertical_rotated: !upright,
                    });
                }
                VPlacedKind::Atomic {
                    mut node,
                    width,
                    advance,
                } => {
                    let mb = node.dims.margin_box();
                    let target_x = x_col + ((thickness - width) * 0.5).max(0.0);
                    let target_y = content.y + placed.y_rel;
                    node.translate_subtree(target_x - mb.x, target_y - mb.y);
                    parent.children.push(node);
                    max_len = max_len.max(placed.y_rel + advance);
                }
            }
        }
    }

    let mut bounds_starts: HashMap<NodeId, (f32, f32)> = HashMap::new();
    for (anchor, col_idx, y_rel, _item_idx) in anchors {
        let x_col = col_xs.get(col_idx).copied().unwrap_or(content.x);
        let y_abs = content.y + y_rel;
        match anchor {
            InlineAnchor::Empty(id) => {
                let mut item = LayoutNode::new(
                    Some(id),
                    ctx.styles.get(&id).cloned().unwrap_or_default(),
                );
                item.dims.content = Rect {
                    x: x_col,
                    y: y_abs,
                    width: 0.0,
                    height: thickness,
                };
                parent.children.push(item);
            }
            InlineAnchor::Positioned(id) => {
                ctx.static_positions.insert(
                    id,
                    StaticPosition {
                        x: x_col - content.x,
                        y: y_rel,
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
                    let rect_width = (start_x.max(x_col) - rect_x) + thickness;
                    let rect_height = if columns_spanned {
                        (content.y + max_len - rect_y).max(thickness)
                    } else {
                        (y_abs - start_y).abs().max(thickness)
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
                ctx.inline_containers.insert(
                    id,
                    Rect {
                        x: x_col - content.x,
                        y: y_abs - content.y,
                        width: thickness,
                        height: (max_len - y_rel).max(0.0),
                    },
                );
            }
            InlineAnchor::End(_) => {}
        }
    }
    max_len
}

fn layout_vertical_inline_batch(
    ctx: &mut LayoutSession<'_, '_>,
    parent: &mut LayoutNode,
    items: &[FlowItem],
    pos_cb: Rect,
    limit: Option<f32>,
) -> f32 {
    if items.is_empty() {
        return 0.0;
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
        return 0.0;
    }
    let content = parent.dims.content;
    layout_vertical_atoms(ctx, parent, atoms, content, limit)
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
    let limit = if cb_height_definite && pos_cb.height > 0.0 {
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
                    let used = layout_vertical_inline_batch(ctx, ln, &items, pos_cb, limit);
                    max_inline = max_inline.max(used);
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
                let mb = cbox.dims.margin_box();
                let target_left = if block_rtl {
                    cursor - mb.width
                } else {
                    cursor
                };
                cbox.translate_subtree(target_left - mb.x, cy - mb.y);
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
        let used = layout_vertical_inline_batch(ctx, ln, &batch, pos_cb, limit);
        max_inline = max_inline.max(used);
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
