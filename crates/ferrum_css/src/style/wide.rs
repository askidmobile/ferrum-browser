//! Resolve CSS-wide keywords after variable substitution. Explicit
//! inheritance copies computed values, even for non-inherited properties.
//! Shorthands must copy only their longhands (e.g. border excludes radii).
use super::*;

thread_local! {
    static INITIAL: ComputedStyle = ComputedStyle::default();
}

pub(super) fn initial_color() -> CssColor {
    INITIAL.with(|style| style.color)
}

fn inherited(name: &str) -> bool {
    matches!(
        name,
        "color"
            | "direction"
            | "color-scheme"
            | "fill"
            | "stroke"
            | "fill-opacity"
            | "stroke-opacity"
            | "stroke-width"
            | "stroke-linecap"
            | "stroke-dashoffset"
            | "stroke-dasharray"
            | "fill-rule"
            | "text-anchor"
            | "dominant-baseline"
            | "visibility"
            | "font"
            | "font-family"
            | "font-kerning"
            | "font-variant-ligatures"
            | "font-feature-settings"
            | "font-variation-settings"
            | "font-stretch"
            | "font-width"
            | "font-size"
            | "font-weight"
            | "font-style"
            | "line-height"
            | "letter-spacing"
            | "text-align"
            | "text-shadow"
            | "white-space"
            | "text-wrap"
            | "text-wrap-mode"
            | "text-wrap-style"
            | "word-break"
            | "overflow-wrap"
            | "hyphens"
            | "line-break"
            | "writing-mode"
            | "text-orientation"
            | "text-transform"
            | "list-style"
            | "list-style-type"
            | "border-collapse"
            | "border-spacing"
            | "caption-side"
            | "cursor"
            | "pointer-events"
            | "accent-color"
            | "scrollbar-color"
    )
}

fn text_prop_mask(name: &str) -> u16 {
    use super::text_prop_bits::*;
    match name {
        "color" => COLOR,
        "font-weight" => FONT_WEIGHT,
        "font-style" => FONT_STYLE,
        "font-size" => FONT_SIZE,
        "line-height" => LINE_HEIGHT,
        "font-family" => FONT_FAMILY,
        "font" => FONT_WEIGHT | FONT_STYLE | FONT_SIZE | LINE_HEIGHT | FONT_FAMILY,
        "letter-spacing" => LETTER_SPACING,
        "text-transform" => TEXT_TRANSFORM,
        "visibility" => VISIBILITY,
        "text-decoration" | "text-decoration-line" => TEXT_DECORATION,
        _ => 0,
    }
}

pub(super) fn apply(st: &mut ComputedStyle, parent: &ComputedStyle, name: &str, value: &str) {
    let name = crate::shorthand::canonical_property_alias(name);
    let explicit_inherit = value.eq_ignore_ascii_case("inherit");
    let unset = value.eq_ignore_ascii_case("unset")
        || value.eq_ignore_ascii_case("revert")
        || value.eq_ignore_ascii_case("revert-layer");
    let inherit = explicit_inherit || unset && inherited(name);
    if name == "all" {
        let mut reset = if inherit {
            parent.clone()
        } else if unset {
            ComputedStyle::inherit_from(parent)
        } else {
            ComputedStyle::default()
        };
        reset.explicit_decoration_inherit = inherit;
        // `all: inherit` copies non-inherited parent values too; remember the
        // parent dependency for incremental deltas (unlike `all: unset`).
        reset.parent_dependent = explicit_inherit;
        reset.own_text_props = if inherit || unset {
            0
        } else {
            super::text_prop_bits::ALL_FIRST_LINE
        };
        // Custom properties, `direction`, and `unicode-bidi` are excluded per CSS Cascade 4 §3.1.
        // Generated content belongs to the pseudo-elements and is cascaded separately.
        reset.custom_props = st.custom_props.clone();
        reset.direction_rtl = st.direction_rtl;
        reset.unicode_bidi = st.unicode_bidi;
        reset.before_content = st.before_content.take();
        reset.after_content = st.after_content.take();
        reset.before_out_of_flow = st.before_out_of_flow;
        reset.after_out_of_flow = st.after_out_of_flow;
        reset.after_positioned = None;
        reset.before_block = None;
        reset.after_block = None;
        reset.progress_webkit = None;
        reset.meter_webkit = None;
        reset.first_letter = None;
        reset.first_line = None;
        *st = reset;
        return;
    }
    let mask = text_prop_mask(name);
    if inherit {
        copy(st, parent, name);
        // `outline-color` stores `currentcolor` as `None`; `copy` preserves the
        // `Option`, and CSS Color 4 §6.4 resolves `currentcolor` against the
        // inheriting element's own `color` (not the parent's resolved color).
        st.own_text_props &= !mask;
    } else {
        INITIAL.with(|initial| copy(st, initial, name));
        st.own_text_props |= mask;
    }
    if explicit_inherit && !inherited(name) {
        // Explicitly inherited non-inherited property: its computed value
        // mirrors the parent's current value and can change without any
        // inherited property differing.
        st.parent_dependent = true;
    }
    if mask == super::text_prop_bits::TEXT_DECORATION {
        st.explicit_decoration_inherit = inherit;
    }
    if matches!(name, "background" | "background-color") {
        if explicit_inherit
            || value.eq_ignore_ascii_case("initial")
            || value.eq_ignore_ascii_case("unset")
        {
            st.background_authored = true;
        } else {
            st.background_authored = false;
        }
    }
}

pub(super) fn copy_all(st: &mut ComputedStyle, from: &ComputedStyle) {
    let mut reset = from.clone();
    reset.custom_props = st.custom_props.clone();
    reset.direction_rtl = st.direction_rtl;
    reset.unicode_bidi = st.unicode_bidi;
    reset.before_content = st.before_content.take();
    reset.after_content = st.after_content.take();
    reset.before_out_of_flow = st.before_out_of_flow;
    reset.after_out_of_flow = st.after_out_of_flow;
    reset.after_positioned = None;
    reset.before_block = None;
    reset.after_block = None;
    reset.progress_webkit = None;
    reset.meter_webkit = None;
    reset.first_letter = None;
    reset.first_line = None;
    *st = reset;
}

pub(super) fn copy(st: &mut ComputedStyle, from: &ComputedStyle, name: &str) {
    let name = crate::shorthand::canonical_property_alias(name);
    macro_rules! fields {
        ($($field:ident),+) => {{ $(st.$field=from.$field.clone();)+ }};
    }
    let text_mask = text_prop_mask(name);
    if text_mask != 0 {
        st.own_text_props = (st.own_text_props & !text_mask) | (from.own_text_props & text_mask);
    }
    match name {
        "display" => fields!(display),
        "direction" => fields!(direction_rtl),
        "unicode-bidi" => fields!(unicode_bidi),
        "reading-flow" => fields!(reading_flow),
        "reading-order" => fields!(reading_order),
        "box-sizing" => fields!(box_sizing),
        "position" => fields!(position),
        "top" | "inset-block-start" => fields!(top),
        "right" | "inset-inline-end" => fields!(right),
        "bottom" | "inset-block-end" => fields!(bottom),
        "left" | "inset-inline-start" => fields!(left),
        "inset" => fields!(top, right, bottom, left),
        "inset-inline" => fields!(left, right),
        "inset-block" => fields!(top, bottom),
        "z-index" => fields!(has_z_index, z_index),
        "isolation" => fields!(isolate),
        "backdrop-filter" | "-webkit-backdrop-filter" => {
            fields!(has_backdrop_filter, backdrop_filters)
        }
        "clip" => fields!(clip_rect),
        "clip-path" | "-webkit-clip-path" => fields!(has_clip_path, clip_inset, clip_path),
        "mix-blend-mode" => fields!(mix_blend_mode_non_normal),
        "perspective" | "-webkit-perspective" => fields!(has_perspective),
        "transform-style" | "-webkit-transform-style" => fields!(preserve_3d),
        "contain" => fields!(contain_layout, contain_paint),
        "will-change" => fields!(will_change_stacking, will_change_containing_block),
        "float" => fields!(float),
        "clear" => fields!(clear),
        "view-transition-name" => fields!(view_transition_name),
        "view-transition-class" => fields!(view_transition_class),
        "scroll-timeline-name" => fields!(scroll_timeline_names),
        "scroll-timeline-axis" => fields!(scroll_timeline_axes),
        "scroll-timeline" => fields!(scroll_timeline_names, scroll_timeline_axes),
        "view-timeline-name" => fields!(view_timeline_names),
        "view-timeline-axis" => fields!(view_timeline_axes),
        "view-timeline-inset" => fields!(view_timeline_insets),
        "view-timeline" => fields!(
            view_timeline_names,
            view_timeline_axes,
            view_timeline_insets
        ),
        "transform" | "-webkit-transform" | "translate" | "rotate" | "scale" => {
            st.transforms.set(name, from.transforms.get(name).clone());
        }
        "transform-origin" | "-webkit-transform-origin" => {
            st.transforms.copy_origin_from(&from.transforms);
        }
        prop if {
            let p = prop.strip_prefix("-webkit-").unwrap_or(prop);
            p == "animation"
                || p == "transition"
                || p.starts_with("animation-")
                || p.starts_with("transition-")
        } =>
        {
            if from.motion.is_some() || st.motion.is_some() {
                let declarations = st.motion.get_or_insert_with(|| {
                    std::sync::Arc::new(crate::motion::Declarations::default())
                });
                std::sync::Arc::make_mut(declarations)
                    .reset_property(prop, from.motion.as_deref());
            }
        }
        "width" | "inline-size" => {
            fields!(width, width_intrinsic);
            st.set_sizing_fn("width", from.get_sizing_fn("width").cloned());
        }
        "min-width" | "min-inline-size" => {
            fields!(min_width, min_width_intrinsic);
            st.set_sizing_fn("min-width", from.get_sizing_fn("min-width").cloned());
        }
        "max-width" | "max-inline-size" => {
            fields!(max_width, max_width_intrinsic);
            st.set_sizing_fn("max-width", from.get_sizing_fn("max-width").cloned());
        }
        "height" | "block-size" => {
            fields!(height, height_intrinsic);
            st.set_sizing_fn("height", from.get_sizing_fn("height").cloned());
        }
        "min-height" | "min-block-size" => {
            fields!(min_height, min_height_intrinsic);
            st.set_sizing_fn("min-height", from.get_sizing_fn("min-height").cloned());
        }
        "max-height" | "max-block-size" => {
            fields!(max_height, max_height_intrinsic);
            st.set_sizing_fn("max-height", from.get_sizing_fn("max-height").cloned());
        }
        "max-size" => {
            fields!(
                max_width,
                max_width_intrinsic,
                max_height,
                max_height_intrinsic
            );
            st.set_sizing_fn("max-width", from.get_sizing_fn("max-width").cloned());
            st.set_sizing_fn("max-height", from.get_sizing_fn("max-height").cloned());
        }
        "aspect-ratio" => fields!(aspect_ratio),
        "object-fit" => fields!(object_fit),
        "object-position" => fields!(object_position),
        "margin" => fields!(margin_top, margin_right, margin_bottom, margin_left),
        "margin-inline" => fields!(margin_right, margin_left),
        "margin-block" => fields!(margin_top, margin_bottom),
        "margin-top" | "margin-block-start" => fields!(margin_top),
        "margin-right" | "margin-inline-end" => fields!(margin_right),
        "margin-bottom" | "margin-block-end" => fields!(margin_bottom),
        "margin-left" | "margin-inline-start" => fields!(margin_left),
        "padding" => fields!(padding_top, padding_right, padding_bottom, padding_left),
        "padding-inline" => fields!(padding_right, padding_left),
        "padding-block" => fields!(padding_top, padding_bottom),
        "padding-top" | "padding-block-start" => fields!(padding_top),
        "padding-right" | "padding-inline-end" => fields!(padding_right),
        "padding-bottom" | "padding-block-end" => fields!(padding_bottom),
        "padding-left" | "padding-inline-start" => fields!(padding_left),
        "border-radius" | "-webkit-border-radius" => fields!(border_radius, border_radius_len),
        "border-top-left-radius" => st.set_border_radius_corner(0, from.border_radius_len[0].clone()),
        "border-top-right-radius" => st.set_border_radius_corner(1, from.border_radius_len[1].clone()),
        "border-bottom-right-radius" => st.set_border_radius_corner(2, from.border_radius_len[2].clone()),
        "border-bottom-left-radius" => st.set_border_radius_corner(3, from.border_radius_len[3].clone()),
        "border" => fields!(
            raw_border_width,
            border_styles,
            border_current_color,
            border_top_color,
            border_right_color,
            border_bottom_color,
            border_left_color
        ),
        "border-width" => fields!(raw_border_width),
        "border-color" => fields!(
            border_current_color,
            border_top_color,
            border_right_color,
            border_bottom_color,
            border_left_color
        ),
        "border-style" => fields!(border_styles),
        "border-top-color" => { fields!(border_top_color); st.border_current_color[0] = from.border_current_color[0]; }
        "border-right-color" => { fields!(border_right_color); st.border_current_color[1] = from.border_current_color[1]; }
        "border-bottom-color" => { fields!(border_bottom_color); st.border_current_color[2] = from.border_current_color[2]; }
        "border-left-color" => { fields!(border_left_color); st.border_current_color[3] = from.border_current_color[3]; }
        "border-top"
        | "border-right"
        | "border-bottom"
        | "border-left"
        | "border-top-width"
        | "border-right-width"
        | "border-bottom-width"
        | "border-left-width"
        | "border-top-style"
        | "border-right-style"
        | "border-bottom-style"
        | "border-left-style" => {
            let side = name.split('-').nth(1).unwrap();
            let index = match side {
                "top" => 0,
                "right" => 1,
                "bottom" => 2,
                _ => 3,
            };
            if !name.ends_with("-style") {
                st.raw_border_width[index] = from.raw_border_width[index];
            }
            if !name.ends_with("-width") {
                st.border_styles[index] = from.border_styles[index];
            }
            if !name.ends_with("-width") && !name.ends_with("-style") {
                st.border_current_color[index] = from.border_current_color[index];
            }
            match name {
                "border-top" => fields!(border_top_color),
                "border-right" => fields!(border_right_color),
                "border-bottom" => fields!(border_bottom_color),
                "border-left" => fields!(border_left_color),
                _ => {}
            }
        }
        "background" => fields!(
            background_color,
            background_authored,
            background_gradient,
            background_image_url,
            background_layers,
            background_pattern,
            background_fixed,
            background_size,
            background_pos_x,
            background_pos_y,
            background_clip_text
        ),
        "background-color" => fields!(background_color, background_authored),
        "background-image" => fields!(background_gradient, background_image_url, background_layers),
        "background-position" => fields!(background_pos_x, background_pos_y),
        "background-position-x" => fields!(background_pos_x),
        "background-position-y" => fields!(background_pos_y),
        "background-repeat" | "background-origin" | "background-clip" | "-webkit-background-clip" => {
            let apply = |pattern: &mut BgPattern, source: BgPattern| match name {
                "background-repeat" => pattern.repeat = source.repeat,
                "background-origin" => pattern.origin = source.origin,
                _ => pattern.clip = source.clip,
            };
            apply(&mut st.background_pattern, from.background_pattern);
            if name.ends_with("-clip") {
                st.background_clip_text = from.background_clip_text;
            }
            let count = from.background_layers.len();
            if count > 1 {
                ensure_bg_layer_slots(st, count);
            }
            for (i, layer) in st.background_layers.iter_mut().enumerate() {
                let source = from.background_layers.get(i % count.max(1))
                    .map_or(from.background_pattern, |l| l.pattern);
                apply(&mut layer.pattern, source);
            }
        }
        "background-attachment" => fields!(background_fixed),
        "background-size" => fields!(background_size),
        "box-shadow" | "-webkit-box-shadow" => fields!(box_shadows),
        "text-shadow" => fields!(text_shadow),
        "mask" | "mask-image" | "-webkit-mask" | "-webkit-mask-image" => {
            fields!(has_mask_image, mask_image_url, mask_gradients)
        }
        "appearance" | "-webkit-appearance" | "-moz-appearance" => fields!(appearance_none),
        "accent-color" => fields!(accent_color),
        "color" => fields!(color),
        "fill" => {
            fields!(fill);
            st.set_fill_url(from.vector_style().fill_url.clone());
        }
        "stroke" => {
            fields!(stroke);
            st.set_stroke_url(from.vector_style().stroke_url.clone());
        }
        "fill-opacity" | "stroke-opacity" | "stroke-width" | "stroke-linecap"
        | "stroke-dashoffset" | "stroke-dasharray" | "fill-rule" | "text-anchor"
        | "dominant-baseline" => {
            vector::copy(st, from, name)
        }
        "color-scheme" => fields!(dark_color_scheme, color_scheme),
        "opacity" => fields!(opacity),
        "filter" | "-webkit-filter" => fields!(filters),
        "visibility" => fields!(visibility_hidden),
        "overflow" | "overflow-x" | "overflow-y" => {
            if name != "overflow-y" {
                st.overflow_x = from.overflow_x
            }
            if name != "overflow-x" {
                st.overflow_y = from.overflow_y
            }
            st.overflow_hidden =
                st.overflow_x != Overflow::Visible || st.overflow_y != Overflow::Visible;
            st.overflow_y_scrollable = matches!(
                st.overflow_y.computed(st.overflow_x),
                Overflow::Auto | Overflow::Scroll
            );
        }
        "scrollbar-width" => fields!(scrollbar_width),
        "scrollbar-color" => fields!(scrollbar_color),
        "scrollbar-gutter" => fields!(scrollbar_gutter),
        "text-overflow" => fields!(text_overflow_ellipsis),
        "line-clamp" | "-webkit-line-clamp" => fields!(line_clamp),
        "font" => {
            fields!(
                font_family,
                font_size,
                font_weight,
                font_features,
                italic,
                leading,
                line_height
            );
        }
        "font-family" => fields!(font_family),
        "font-size" => fields!(font_size),
        "font-weight" => fields!(font_weight),
        "font-kerning" => st.font_features.kerning = from.font_features.kerning,
        "font-variant-ligatures" => st.font_features.common = from.font_features.common,
        "font-feature-settings" => st.font_features.settings = from.font_features.settings,
        "font-variation-settings" => st.font_features.variations = from.font_features.variations,
        "font-stretch" | "font-width" => st.font_features.stretch = from.font_features.stretch,
        "font-style" => fields!(italic),
        "line-height" => {
            fields!(leading, line_height);
        }
        "letter-spacing" => fields!(letter_spacing),
        "text-align" => fields!(text_align),
        "text-decoration" | "text-decoration-line" => fields!(underline, line_through, explicit_decoration_inherit),
        "text-transform" => fields!(text_transform),
        "white-space" => fields!(white_space),
        "text-wrap" | "text-wrap-mode" => {
            st.white_space = st.white_space.with_wrap(from.white_space.allows_wrap());
            if name == "text-wrap" {
                st.text_wrap_balance = from.text_wrap_balance;
            }
        }
        "text-wrap-style" => fields!(text_wrap_balance),
        "word-break" => fields!(word_break),
        "overflow-wrap" => fields!(overflow_wrap),
        "hyphens" => fields!(hyphens),
        "line-break" => fields!(line_break),
        "writing-mode" => fields!(writing_mode),
        "text-orientation" => fields!(text_orientation),
        "scroll-snap-type" => fields!(scroll_snap_type),
        "scroll-snap-align" => fields!(scroll_snap_align_block, scroll_snap_align_inline),
        "scroll-snap-stop" => fields!(scroll_snap_stop_always),
        "scroll-padding" => fields!(scroll_padding_top, scroll_padding_right, scroll_padding_bottom, scroll_padding_left),
        "scroll-padding-top" | "scroll-padding-block-start" => fields!(scroll_padding_top),
        "scroll-padding-right" | "scroll-padding-inline-end" => fields!(scroll_padding_right),
        "scroll-padding-bottom" | "scroll-padding-block-end" => fields!(scroll_padding_bottom),
        "scroll-padding-left" | "scroll-padding-inline-start" => fields!(scroll_padding_left),
        "scroll-padding-block" => fields!(scroll_padding_top, scroll_padding_bottom),
        "scroll-padding-inline" => fields!(scroll_padding_left, scroll_padding_right),
        "scroll-margin" => fields!(scroll_margin_top, scroll_margin_right, scroll_margin_bottom, scroll_margin_left),
        "scroll-margin-top" | "scroll-margin-block-start" => fields!(scroll_margin_top),
        "scroll-margin-right" | "scroll-margin-inline-end" => fields!(scroll_margin_right),
        "scroll-margin-bottom" | "scroll-margin-block-end" => fields!(scroll_margin_bottom),
        "scroll-margin-left" | "scroll-margin-inline-start" => fields!(scroll_margin_left),
        "scroll-margin-block" => fields!(scroll_margin_top, scroll_margin_bottom),
        "scroll-margin-inline" => fields!(scroll_margin_left, scroll_margin_right),
        "overscroll-behavior" => fields!(overscroll_behavior_x, overscroll_behavior_y),
        "overscroll-behavior-x" => fields!(overscroll_behavior_x),
        "overscroll-behavior-y" => fields!(overscroll_behavior_y),
        "vertical-align" => fields!(cell_align, vertical_align),
        "flex" => {
            fields!(flex_grow, flex_shrink, flex_basis, flex_basis_intrinsic);
            st.set_sizing_fn("flex-basis", from.get_sizing_fn("flex-basis").cloned());
        }
        "flex-grow" => fields!(flex_grow),
        "flex-shrink" => fields!(flex_shrink),
        "flex-basis" => {
            fields!(flex_basis, flex_basis_intrinsic);
            st.set_sizing_fn("flex-basis", from.get_sizing_fn("flex-basis").cloned());
        }
        "container" => fields!(container_name,container_type),
        "container-name" => fields!(container_name),
        "container-type" => fields!(container_type),
        "flex-direction" => fields!(flex_direction),
        "flex-wrap" => fields!(flex_wrap),
        "flex-flow" => fields!(flex_direction, flex_wrap),
        "order" => fields!(order),
        "align-items" => fields!(align_items),
        "justify-items" => fields!(justify_items),
        "place-items" => fields!(align_items, justify_items),
        "align-self" => fields!(align_self),
        "justify-self" => fields!(justify_self),
        "place-self" => fields!(align_self, justify_self),
        "justify-content" => fields!(justify_content),
        "align-content" => fields!(align_content),
        "place-content" => fields!(align_content, justify_content),
        "columns" => {
            st.multicol.count = from.multicol.count;
            st.multicol.width = from.multicol.width;
        }
        "column-count" => st.multicol.count = from.multicol.count,
        "column-width" => st.multicol.width = from.multicol.width,
        "column-fill" => st.multicol.fill_auto = from.multicol.fill_auto,
        "gap" | "grid-gap" => {
            fields!(row_gap, column_gap, row_gap_normal, column_gap_normal);
            st.multicol.explicit_gap = from.multicol.explicit_gap;
        }
        "column-gap" | "grid-column-gap" => {
            fields!(column_gap, column_gap_normal);
            st.multicol.explicit_gap = from.multicol.explicit_gap;
        }
        "row-gap" | "grid-row-gap" => fields!(row_gap, row_gap_normal),
        "grid-auto-flow" => fields!(grid_auto_flow_column, grid_auto_flow_dense),
        "grid-auto-rows" => fields!(grid_auto_rows),
        "grid-auto-columns" => fields!(grid_auto_columns),
        "grid-template" => fields!(
            grid_template_columns,
            grid_col_line_names,
            grid_auto_fit_min,
            grid_template_rows,
            grid_row_line_names,
            grid_template_areas
        ),
        "grid" => fields!(
            grid_template_columns,
            grid_col_line_names,
            grid_auto_fit_min,
            grid_template_rows,
            grid_row_line_names,
            grid_template_areas,
            grid_auto_flow_column,
            grid_auto_flow_dense,
            grid_auto_rows,
            grid_auto_columns
        ),
        "grid-template-columns" => fields!(
            grid_template_columns,
            grid_col_line_names,
            grid_auto_fit_min
        ),
        "grid-template-rows" => fields!(grid_template_rows, grid_row_line_names),
        "grid-template-areas" => fields!(grid_template_areas),
        "grid-area" => fields!(grid_column, grid_row),
        "grid-row" => fields!(grid_row),
        "grid-column" => fields!(grid_column),
        "grid-row-start" => st.grid_row.start = from.grid_row.start.clone(),
        "grid-row-end" => st.grid_row.end = from.grid_row.end.clone(),
        "grid-column-start" => st.grid_column.start = from.grid_column.start.clone(),
        "grid-column-end" => st.grid_column.end = from.grid_column.end.clone(),
        "list-style-type" | "list-style" => fields!(list_style_type),
        "caption-side" => fields!(caption_bottom),
        "border-spacing" => fields!(border_spacing, border_spacing_y),
        "border-collapse" => fields!(border_collapse),
        "table-layout" => fields!(table_fixed),
        "cursor" => fields!(cursor_pointer, cursor),
        "pointer-events" => {
            fields!(pointer_events_none);
            st.pointer_events = from.pointer_events.or(Some(super::PointerEvents::Auto));
        }
        "outline" => fields!(outline_none, outline_visible, outline_width, outline_color),
        "outline-style" => fields!(outline_none, outline_visible),
        "outline-width" => fields!(outline_width),
        "outline-offset" => fields!(outline_offset),
        "outline-color" => fields!(outline_color),
        "content" => fields!(content_url),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        Display, InteractionState, LengthVal, MediaViewport, compute_styles, parse_stylesheet,
    };
    use ferrum_html::parse_html;
    #[test]
    fn an_inner_background_follows_each_parent_corner() {
        let doc = parse_html("<section><div id=inner></div><div id=sibling></div></section>");
        let sheet = parse_stylesheet(
            r#"
            section { display:flex; border-radius:26px; border-bottom-left-radius:0; border-bottom-right-radius:4px;
                      background:#373737; width:20em; padding:2px 4px; }
            #inner { display:inherit; border-radius: inherit; border-top-left-radius:initial;
                     background:inherit; padding:inherit; width:inherit; }
        "#,
        );
        let styles = compute_styles(
            &doc,
            &[sheet],
            MediaViewport {
                width: 900.,
                height: 600.,
                dark_mode: false,
                reduced_motion: false,
            },
            &InteractionState::default(),
        );
        let inner = &styles[&doc.get_element_by_id("inner").unwrap()];
        let section = &styles[&doc.nodes[doc.get_element_by_id("inner").unwrap().0]
            .parent
            .unwrap()];
        let sibling = &styles[&doc.get_element_by_id("sibling").unwrap()];
        assert_eq!(inner.border_radius, [0., 26., 4., 0.]);
        assert_eq!(section.border_radius, [26., 26., 4., 0.]);
        assert_eq!(sibling.border_radius, [0.; 4]);
        assert_eq!(inner.background_color, section.background_color);
        assert_eq!(inner.width, section.width);
        assert_eq!(inner.display, Display::Flex);
        assert_eq!(inner.padding_right, LengthVal::Px(4.));
    }
    #[test]
    fn unset_restores_inherited_and_initial_values_but_all_preserves_variables() {
        let doc = parse_html("<section><div id=a></div><div id=b></div></section>");
        let sheet = parse_stylesheet(
            r#"
            section { font-size:24px; color:red; }
            div {display:block; font-size:10px; color:green; opacity:.5; width:50%; border-radius:18px; --unit:2em}
            #a {color:unset; opacity:unset; border-top-right-radius:unset; font-size:unset; height:var(--unit)}
            #b {all:unset; height:var(--unit)}
        "#,
        );
        let styles = compute_styles(
            &doc,
            &[sheet],
            MediaViewport {
                width: 900.,
                height: 600.,
                dark_mode: false,
                reduced_motion: false,
            },
            &InteractionState::default(),
        );
        let a = &styles[&doc.get_element_by_id("a").unwrap()];
        let b = &styles[&doc.get_element_by_id("b").unwrap()];
        assert_eq!(a.opacity, 1.);
        assert_eq!(a.border_radius, [18., 0., 18., 18.]);
        assert_eq!(a.color, crate::CssColor::rgb(255, 0, 0));
        assert_eq!(a.height, LengthVal::Px(48.));
        assert_eq!(b.height, a.height);
        assert_eq!(b.color, a.color);
        assert_eq!(b.width, LengthVal::Auto);
        assert_eq!(b.border_radius, [0.; 4]);
        assert_eq!(b.display, Display::Inline);
    }
}
