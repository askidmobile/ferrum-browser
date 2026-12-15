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
    if text.is_empty() || is_out_of_flow(pseudo) || block(pseudo) || pseudo.display == Display::None
    {
        return None;
    }
    Some((pseudo, text))
}

pub(super) fn block(style: &ComputedStyle) -> bool {
    matches!(
        style.display,
        Display::Block | Display::Flex | Display::Grid | Display::ListItem | Display::Table
    ) || style.mask_image_url.is_some()
        || style.content_url.is_some()
        || (style.display == Display::InlineBlock
            && (style.background_image_url.is_some()
                || !style.background_layers.is_empty()
                || style.background_gradient.is_some()
                || style.background_color.a > 0
                || !matches!(style.width, LengthVal::Auto | LengthVal::None)
                || !matches!(style.height, LengthVal::Auto | LengthVal::None)))
}

pub(super) fn append(
    ctx: &mut LayoutContext<'_>,
    owner: NodeId,
    style: &ComputedStyle,
    before: bool,
    bg: Option<[u8; 4]>,
    width: f32,
    atoms: &mut Vec<InlineAtom>,
) {
    let Some((pseudo, text)) = part(style, before) else {
        return;
    };
    let bg = if pseudo.background_color.a > 0 {
        Some(pseudo.background_color.to_rgba_array())
    } else {
        bg
    };
    let ascent = Strut::new(ctx.fonts, pseudo).baseline;
    let text = apply_text_transform(text, pseudo.text_transform);
    let space = ctx.fonts.measure_style(" ", pseudo);
    if matches!(pseudo.white_space, WhiteSpace::Pre | WhiteSpace::PreWrap) {
        for (i, line) in text.split('\n').enumerate() {
            if i > 0 {
                atoms.push(InlineAtom::LineBreak);
            }
            if line.is_empty() {
                continue;
            }
            atoms.push(InlineAtom::Word {
                text_node: owner,
                style_node: owner,
                style: pseudo.clone(),
                text: line.to_owned(),
                width: ctx.fonts.measure_style(line, pseudo),
                ascent,
                line_h: pseudo.line_height,
                leading_space: 0.,
                inline_bg: bg,
            });
        }
    } else {
        push_wrappable_words(
            ctx, &text, owner, owner, pseudo, ascent, space, bg, width, atoms,
        );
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
