//! Completed inline generated text is fed to the same whitespace,
//! measurement and wrapping routines as adjacent DOM text. It does not
//! create a DOM node or change child indices.
use super::*;

pub(super) fn part(style: &ComputedStyle, before: bool) -> Option<(&ComputedStyle, &str)> {
    let (pseudo, text) = if before {
        (
            style.before_block.as_deref()?,
            style.before_content.as_deref()?,
        )
    } else {
        (
            style.after_block.as_deref()?,
            style.after_content.as_deref()?,
        )
    };
    if is_out_of_flow(pseudo) || block(pseudo) || pseudo.display == Display::None {
        return None;
    }
    if text.is_empty()
        && !pseudo.display.is_atomic_inline()
        && !pseudo.display.is_list_item()
        && pseudo.mask_image_url.is_none()
        && pseudo.content_url.is_none()
    {
        return None;
    }
    Some((pseudo, text))
}

pub(super) fn block(style: &ComputedStyle) -> bool {
    style.display.is_block_outside()
        || (!style.display.is_inline_outside()
            && style.display != Display::Contents
            && style.display != Display::None)
        || (style.display == Display::Inline
            && (style.mask_image_url.is_some() || style.content_url.is_some()))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn append(
    ctx: &mut LayoutSession<'_, '_>,
    owner: NodeId,
    style: &ComputedStyle,
    before: bool,
    bg: Option<[u8; 4]>,
    width: f32,
    pos_cb: Rect,
    blocked_text_props: u16,
    atoms: &mut Vec<InlineAtom>,
) {
    let Some((pseudo, text)) = part(style, before) else {
        return;
    };
    if pseudo.display.is_atomic_inline()
        || pseudo.display.is_list_item()
        || pseudo.mask_image_url.is_some()
        || pseudo.content_url.is_some()
    {
        let mut pbox = LayoutNode::new(None, pseudo.clone());
        pbox.pseudo_origin = Some(if before {
            PseudoOrigin::Before(owner)
        } else {
            PseudoOrigin::After(owner)
        });
        pbox.has_list_item = pseudo.display.is_list_item();
        let (pad, bdr, mut mar) = resolve_edges(pseudo, width);
        let h_pb = pad.horizontal() + bdr.horizontal();
        let edges = h_pb + mar.horizontal();
        let avail_c = (width - edges).max(0.0);
        let (natural_w, intrinsic) =
            pseudo_intrinsic_widths(ctx.fonts, pseudo, text, width, h_pb, avail_c);
        let fit = if pseudo.width.is_auto() && !pseudo.width_intrinsic.is_intrinsic() {
            Some((natural_w + edges).min(width))
        } else {
            None
        };
        let content_w = resolve_box_width(
            pseudo,
            width,
            pos_cb.height,
            &pad,
            &bdr,
            &mut mar,
            fit,
            intrinsic,
            false,
        );
        let cx = mar.left + bdr.left + pad.left;
        let cy = mar.top + bdr.top + pad.top;
        pbox.dims.padding = pad;
        pbox.dims.border = bdr;
        pbox.dims.margin = mar;
        pbox.dims.content = Rect {
            x: cx,
            y: cy,
            width: content_w,
            height: 0.0,
        };
        let auto_h = if text.is_empty() {
            // Empty `content: ""` inline-block generates no line boxes and therefore
            // no baseline (CSS 2.1 §10.8.1 / CSS Display 3).
            0.0
        } else {
            let mut inner_atoms = Vec::new();
            let text_style = ComputedStyle::inherit_from(pseudo);
            text_atoms(ctx, owner, &text_style, text, None, content_w, 0, &mut inner_atoms);
            layout_inline_atoms(ctx, &mut pbox, owner, inner_atoms, cx, cy, content_w, None)
        };
        let aspect_h = if pseudo.height.is_auto()
            && let Some(ar) = pseudo.aspect_ratio
            && ar > 0.0
            && content_w > 0.0
        {
            let raw_h = if pseudo.box_sizing == BoxSizing::BorderBox {
                let bb_w = content_w + pad.horizontal() + bdr.horizontal();
                ((bb_w / ar) - pad.vertical() - bdr.vertical()).max(0.0)
            } else {
                (content_w / ar).max(0.0)
            };
            Some(apply_explicit_height_constraints(
                pseudo,
                pos_cb.height,
                &pad,
                &bdr,
                raw_h,
            ))
        } else {
            None
        };
        let eff_auto_h = aspect_h.map_or(auto_h, |ah| ah.max(auto_h));
        pbox.natural_height = Some(eff_auto_h);
        pbox.dims.content.height = apply_explicit_height_constraints(
            pseudo,
            pos_cb.height,
            &pad,
            &bdr,
            eff_auto_h,
        );
        if pseudo.display.is_list_item() {
            let ord = ctx.pseudo_list_ordinal(owner, before);
            attach_list_marker(ctx, &mut pbox, pseudo, pos_cb, ord);
        }
        atoms.push(InlineAtom::AtomicBox {
            node: pbox,
            outer_ws: style.white_space,
        });
        return;
    }
    let bg = if pseudo.display != Display::Contents && pseudo.background_color.a > 0 {
        Some(pseudo.background_color.to_rgba_array())
    } else {
        bg
    };
    let overridden_pseudo;
    let eff_pseudo = if style.unicode_bidi.is_override()
        && pseudo.unicode_bidi == ferrum_css::UnicodeBidi::Normal
    {
        let mut p = pseudo.clone();
        p.unicode_bidi = style.unicode_bidi;
        p.direction_rtl = style.direction_rtl;
        overridden_pseudo = p;
        &overridden_pseudo
    } else {
        pseudo
    };
    text_atoms(
        ctx,
        owner,
        eff_pseudo,
        text,
        bg,
        width,
        blocked_text_props | eff_pseudo.own_text_props,
        atoms,
    );
}

#[allow(clippy::too_many_arguments)]
fn text_atoms(
    ctx: &mut LayoutContext<'_>,
    owner: NodeId,
    pseudo: &ComputedStyle,
    text: &str,
    bg: Option<[u8; 4]>,
    width: f32,
    first_line_blocked: u16,
    atoms: &mut Vec<InlineAtom>,
) {
    let ascent = Strut::new(ctx.fonts, pseudo).baseline;
    let space = ctx.fonts.measure_style(" ", pseudo);
    if matches!(pseudo.white_space, WhiteSpace::Pre | WhiteSpace::PreWrap) {
        for (i, line) in text.split('\n').enumerate() {
            if i > 0 {
                atoms.push(InlineAtom::LineBreak);
            }
            if line.is_empty() {
                continue;
            }
            let transformed = apply_text_transform(line, pseudo.text_transform);
            let raw_text = (pseudo.text_transform != TextTransform::None
                && transformed.as_ref() != line)
                .then(|| line.to_owned());
            let text_owned = transformed.into_owned();
            let w = ctx.fonts.measure_style(&text_owned, pseudo);
            atoms.push(InlineAtom::Word {
                text_node: owner,
                style_node: owner,
                style: pseudo.clone(),
                text: text_owned,
                raw_text,
                width: w,
                ascent,
                line_h: pseudo.line_height,
                leading_space: 0.,
                break_before: false,
                vertical_shift: 0.0,
                inline_bg: bg,
                no_inline_box: false,
                first_line_blocked,
            });
        }
    } else {
        push_wrappable_words(
            ctx,
            text,
            owner,
            owner,
            pseudo,
            ascent,
            space,
            0.0,
            bg,
            width,
            false,
            first_line_blocked,
            atoms,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn layout_block_pseudo(
    ctx: &mut LayoutSession<'_, '_>,
    owner: NodeId,
    before: Option<bool>,
    pseudo: &ComputedStyle,
    text: &str,
    origin_x: f32,
    origin_y: f32,
    containing_w: f32,
    pos_cb: Rect,
    shrink_to_fit: Option<f32>,
) -> LayoutNode {
    layout_block_pseudo_with_typo(
        ctx,
        owner,
        before,
        pseudo,
        text,
        origin_x,
        origin_y,
        containing_w,
        pos_cb,
        shrink_to_fit,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn layout_block_pseudo_with_typo(
    ctx: &mut LayoutSession<'_, '_>,
    owner: NodeId,
    before: Option<bool>,
    pseudo: &ComputedStyle,
    text: &str,
    origin_x: f32,
    origin_y: f32,
    containing_w: f32,
    pos_cb: Rect,
    shrink_to_fit: Option<f32>,
    typo: Option<&TypoPropagation>,
) -> LayoutNode {
    let mut pbox = LayoutNode::new(None, pseudo.clone());
    pbox.pseudo_origin = before.map(|b| {
        if b {
            PseudoOrigin::Before(owner)
        } else {
            PseudoOrigin::After(owner)
        }
    });
    pbox.has_list_item = pseudo.display.is_list_item();
    layout_box_internal(ctx, &mut pbox, origin_x, origin_y, containing_w, pos_cb, shrink_to_fit);
    if !text.is_empty() && pbox.text_runs.is_empty() {
        let mut atoms = Vec::new();
        let text_style = ComputedStyle::inherit_from(pseudo);
        let x = pbox.dims.content.x;
        let y = pbox.dims.content.y;
        let w = pbox.dims.content.width;
        text_atoms(ctx, owner, &text_style, text, None, w, 0, &mut atoms);
        let h = layout_inline_atoms_ex(ctx, &mut pbox, owner, atoms, x, y, w, pos_cb, None, typo);
        let eff_h = if pseudo.height.is_auto() && pseudo.aspect_ratio.is_some() {
            h.max(pbox.dims.content.height)
        } else {
            h
        };
        pbox.natural_height = Some(eff_h);
        pbox.dims.content.height = apply_explicit_height_constraints(
            pseudo,
            pos_cb.height,
            &pbox.dims.padding,
            &pbox.dims.border,
            eff_h,
        );
    }
    if pseudo.display.is_list_item() {
        let ord = before.map_or(1, |b| ctx.pseudo_list_ordinal(owner, b));
        attach_list_marker(ctx, &mut pbox, pseudo, pos_cb, ord);
    }
    pbox
}

/// Pseudo-elements are first/last in DOM order and take part in flex
/// sizing. The anonymous box owns the background; the originating element
/// owns text hit tests. Do not create synthetic DOM nodes or duplicate IDs.
pub(super) fn flex_box(
    ctx: &mut LayoutSession<'_, '_>,
    parent: &LayoutNode,
    item: &FlexChild,
    outer_width: Option<f32>,
    containing_height: f32,
) -> LayoutNode {
    flex_box_in_area(
        ctx,
        parent,
        item,
        parent.dims.content.width,
        outer_width,
        containing_height,
    )
}

fn pseudo_intrinsic_widths(
    fonts: &mut FontSystem,
    style: &ComputedStyle,
    text: &str,
    cw: f32,
    h_pb: f32,
    avail_c: f32,
) -> (f32, IntrinsicWidths) {
    let (raw_min, raw_max) = if text.is_empty() {
        (0.0, 0.0)
    } else {
        let vis = apply_text_transform(text, style.text_transform);
        (
            min_content_text_width(fonts, &vis, style),
            fonts.measure_style(&vis, style),
        )
    };
    let to_content = |px: f32| {
        if style.box_sizing == BoxSizing::BorderBox {
            (px - h_pb).max(0.0)
        } else {
            px.max(0.0)
        }
    };
    let resolve_kind = |prop_name: &str, kind: IntrinsicSize| match kind {
        IntrinsicSize::None | IntrinsicSize::Stretch => avail_c.max(0.0),
        IntrinsicSize::StretchFn => style
            .get_sizing_fn(prop_name)
            .and_then(|l| l.resolve(cw.max(0.0)))
            .map(to_content)
            .unwrap_or(avail_c.max(0.0)),
        IntrinsicSize::MaxContent | IntrinsicSize::Content => raw_max,
        IntrinsicSize::MinContent => raw_min,
        IntrinsicSize::FitContent => raw_max.min(avail_c.max(0.0).max(raw_min)),
        IntrinsicSize::FitContentFn => {
            let arg = style
                .get_sizing_fn(prop_name)
                .and_then(|l| l.resolve(cw.max(0.0)))
                .map(to_content)
                .unwrap_or(avail_c.max(0.0));
            raw_max.min(arg.max(raw_min))
        }
    };
    let intrinsic = IntrinsicWidths {
        width: (style.width.is_auto() && style.width_intrinsic.is_intrinsic())
            .then(|| resolve_kind("width", style.width_intrinsic)),
        min: (style.min_width.is_auto() && style.min_width_intrinsic.is_intrinsic())
            .then(|| resolve_kind("min-width", style.min_width_intrinsic)),
        max: (matches!(style.max_width, LengthVal::None)
            && style.max_width_intrinsic.is_intrinsic())
        .then(|| resolve_kind("max-width", style.max_width_intrinsic)),
    };
    (raw_max, intrinsic)
}

pub(super) fn flex_box_in_area(
    ctx: &mut LayoutSession<'_, '_>,
    parent: &LayoutNode,
    item: &FlexChild,
    cw: f32,
    outer_width: Option<f32>,
    containing_height: f32,
) -> LayoutNode {
    let (pseudo, text) = item.generated(ctx.styles, &parent.style).unwrap();
    let owner = item.pseudo_owner().or(parent.dom_node).unwrap_or(NodeId(0));
    let pseudo_before = match item {
        FlexChild::Pseudo { before, .. } => Some(*before),
        _ => None,
    };
    let mut style = pseudo.clone();
    let text = text.to_owned();
    style.display = style.display.blockify();
    style.float = FloatMode::None;
    let (pad, border, mut margin) = resolve_edges(&style, cw);
    let h_pb = pad.horizontal() + border.horizontal();
    let edges = h_pb + margin.horizontal();
    let width = if let Some(outer) = outer_width {
        (outer - edges).max(0.)
    } else {
        let avail_c = (cw - edges).max(0.0);
        let (natural, intrinsic) =
            pseudo_intrinsic_widths(ctx.fonts, &style, &text, cw, h_pb, avail_c);
        let fit = (style.width.is_auto() && !style.width_intrinsic.is_intrinsic())
            .then_some(natural + edges);
        resolve_box_width(
            &style,
            cw,
            containing_height,
            &pad,
            &border,
            &mut margin,
            fit,
            intrinsic,
            false,
        )
    };
    let mut node = LayoutNode::new(None, style);
    node.has_list_item = node.style.display.is_list_item();
    node.pseudo_origin = match item {
        FlexChild::Pseudo { owner, before } => (*owner).or(parent.dom_node).map(|id| {
            if *before {
                PseudoOrigin::Before(id)
            } else {
                PseudoOrigin::After(id)
            }
        }),
        FlexChild::Node(_) | FlexChild::TextRun(_) => None,
    };
    node.bfc_item = true;
    node.dims.padding = pad;
    node.dims.border = border;
    node.dims.margin = margin;
    let x = margin.left + border.left + pad.left;
    let y = margin.top + border.top + pad.top;
    node.dims.content = Rect { x, y, width, height: 0. };
    let height = if text.is_empty() {
        0.
    } else {
        let mut atoms = Vec::new();
        let text_style = ComputedStyle::inherit_from(&node.style);
        text_atoms(ctx, owner, &text_style, &text, None, width, 0, &mut atoms);
        layout_inline_atoms(ctx, &mut node, owner, atoms, x, y, width, None)
    };
    let aspect_h = if node.style.height.is_auto()
        && let Some(ar) = node.style.aspect_ratio
        && ar > 0.0
        && width > 0.0
    {
        let raw_h = if node.style.box_sizing == BoxSizing::BorderBox {
            let bb_w = width + pad.horizontal() + border.horizontal();
            ((bb_w / ar) - pad.vertical() - border.vertical()).max(0.0)
        } else {
            (width / ar).max(0.0)
        };
        Some(apply_explicit_height_constraints(
            &node.style,
            containing_height,
            &pad,
            &border,
            raw_h,
        ))
    } else {
        None
    };
    let eff_auto_h = aspect_h.map_or(height, |ah| ah.max(height));
    node.natural_height = Some(eff_auto_h);
    node.dims.content.height = apply_explicit_height_constraints(
        &node.style,
        containing_height,
        &pad,
        &border,
        eff_auto_h,
    );
    if node.style.display.is_list_item() {
        let st = node.style.clone();
        let ord = pseudo_before.map_or(1, |b| ctx.pseudo_list_ordinal(owner, b));
        attach_list_marker(
            ctx,
            &mut node,
            &st,
            Rect {
                x: 0.0,
                y: 0.0,
                width: cw,
                height: containing_height,
            },
            ord,
        );
    }
    node
}

pub(super) fn intrinsic_pseudo(
    fonts: &mut FontSystem,
    pseudo: &ComputedStyle,
    text: &str,
    flex: bool,
    sum: &mut f32,
    leading: &mut f32,
    pending: &mut f32,
) {
    if pseudo.display.is_atomic_inline() {
        let (pad, bdr, mar) = resolve_edges(pseudo, 0.0);
        let edges = pad.horizontal() + bdr.horizontal() + mar.horizontal();
        let w = if let Some(explicit) = pseudo.width.resolve(0.0) {
            if pseudo.box_sizing == BoxSizing::BorderBox {
                explicit.max(pad.horizontal() + bdr.horizontal()) + mar.horizontal()
            } else {
                explicit.max(0.0) + edges
            }
        } else {
            let t = apply_text_transform(text, pseudo.text_transform);
            fonts.measure_style(&t, pseudo) + edges
        };
        if *sum > 0.0 {
            *sum += *pending;
        }
        *pending = 0.0;
        *sum += w;
    } else {
        intrinsic_text(fonts, pseudo, text, flex, sum, leading, pending);
    }
}

pub(super) fn intrinsic_text(
    fonts: &mut FontSystem,
    style: &ComputedStyle,
    text: &str,
    flex: bool,
    sum: &mut f32,
    leading: &mut f32,
    pending: &mut f32,
) {
    let transformed = apply_text_transform(text, style.text_transform);
    let preserve = matches!(style.white_space, WhiteSpace::Pre | WhiteSpace::PreWrap);
    let before = !flex && !preserve && transformed.starts_with(is_css_collapsible_ws);
    let after = !flex && !preserve && transformed.ends_with(is_css_collapsible_ws);
    let space = if before || after {
        fonts.measure_style(" ", style)
    } else {
        0.
    };
    let clean = if preserve {
        transformed
    } else {
        std::borrow::Cow::Owned(collapse_whitespace(&transformed))
    };
    if before {
        *pending = pending.max(space);
    }
    if !clean.is_empty() {
        if *sum > 0. {
            *sum += *pending;
        } else {
            *leading = leading.max(*pending);
        }
        *pending = if after { space } else { 0. };
        *sum += clean
            .split('\n')
            .map(|line| fonts.measure_style(line, style))
            .fold(0., f32::max);
    }
}
