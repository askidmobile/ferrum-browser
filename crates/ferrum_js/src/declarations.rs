//! CSSStyleDeclaration objects. Inline declarations belong to the element;
//! computed declarations are live, read-only views of the current layout.
use crate::JsRuntime;
use crate::value::{JsVal, ObjectKind};
use crate::web_apis::{camel_to_kebab, unwrap_dom_node};
use ferrum_css::shorthand::{
    apply_declaration_to_list, canonical_property_alias, declared_property_names,
    excluded_from_all, expand_declaration_list, needs_cssom_override, property_value,
    remove_property_from_list, serialize_cssom_declarations,
};
use ferrum_css::{BoxSizing, CssColor, Declaration, GridTrack, LengthVal, parse_declarations};
use ferrum_html::NodeId;

const RESOLVED: &[&str] = &[
    "align-items",
    "align-self",
    "animation-delay",
    "animation-direction",
    "animation-duration",
    "animation-fill-mode",
    "animation-iteration-count",
    "animation-name",
    "animation-play-state",
    "animation-range",
    "animation-range-end",
    "animation-range-start",
    "animation-timeline",
    "animation-timing-function",
    "scroll-timeline",
    "scroll-timeline-axis",
    "scroll-timeline-name",
    "view-timeline",
    "view-timeline-axis",
    "view-timeline-inset",
    "view-timeline-name",
    "view-transition-class",
    "view-transition-name",
    "background-color",
    "background-image",
    "background-position",
    "background-position-x",
    "background-position-y",
    "backdrop-filter",
    "border-bottom-color",
    "border-bottom-left-radius",
    "border-bottom-right-radius",
    "border-bottom-width",
    "border-left-color",
    "border-left-width",
    "border-right-color",
    "border-right-width",
    "border-top-color",
    "border-top-left-radius",
    "border-top-right-radius",
    "border-top-width",
    "bottom",
    "box-shadow",
    "box-sizing",
    "clip-path",
    "color",
    "color-scheme",
    "column-count",
    "column-fill",
    "column-width",
    "column-gap",
    "cursor",
    "display",
    "direction",
    "dominant-baseline",
    "fill",
    "fill-opacity",
    "fill-rule",
    "filter",
    "flex-basis",
    "container",
    "container-name",
    "container-type",
    "flex-direction",
    "flex-grow",
    "flex-shrink",
    "flex-wrap",
    "float",
    "font-family",
    "font-size",
    "font-style",
    "font-weight",
    "font-kerning",
    "font-variation-settings",
    "font-stretch",
    "font-width",
    "font-variant-ligatures",
    "height",
    "justify-content",
    "align-content",
    "place-content",
    "flex-flow",
    "left",
    "letter-spacing",
    "line-height",
    "margin-bottom",
    "margin-left",
    "margin-right",
    "margin-top",
    "max-height",
    "max-width",
    "min-height",
    "min-width",
    "object-fit",
    "object-position",
    "opacity",
    "order",
    "outline-color",
    "overflow",
    "overflow-x",
    "overflow-y",
    "padding-bottom",
    "padding-left",
    "padding-right",
    "padding-top",
    "pointer-events",
    "position",
    "reading-flow",
    "reading-order",
    "right",
    "row-gap",
    "scrollbar-color",
    "scrollbar-gutter",
    "scrollbar-width",
    "stroke",
    "stroke-dasharray",
    "stroke-dashoffset",
    "stroke-linecap",
    "stroke-opacity",
    "stroke-width",
    "text-align",
    "text-anchor",
    "vertical-align",
    "text-overflow",
    "text-transform",
    "text-wrap",
    "text-wrap-mode",
    "text-wrap-style",
    "top",
    "transform",
    "transition-behavior",
    "transition-delay",
    "transition-duration",
    "transition-property",
    "transition-timing-function",
    "visibility",
    "white-space",
    "width",
    "z-index",
    "word-break",
    "overflow-wrap",
    "hyphens",
    "line-break",
    "writing-mode",
    "text-orientation",
    "scroll-snap-type",
    "scroll-snap-align",
    "scroll-snap-stop",
    "scroll-padding",
    "scroll-padding-top",
    "scroll-padding-right",
    "scroll-padding-bottom",
    "scroll-padding-left",
    "scroll-padding-block",
    "scroll-padding-block-start",
    "scroll-padding-block-end",
    "scroll-padding-inline",
    "scroll-padding-inline-start",
    "scroll-padding-inline-end",
    "scroll-margin",
    "scroll-margin-top",
    "scroll-margin-right",
    "scroll-margin-bottom",
    "scroll-margin-left",
    "scroll-margin-block",
    "scroll-margin-block-start",
    "scroll-margin-block-end",
    "scroll-margin-inline",
    "scroll-margin-inline-start",
    "scroll-margin-inline-end",
    "overscroll-behavior",
    "overscroll-behavior-x",
    "overscroll-behavior-y",
    "overscroll-behavior-block",
    "overscroll-behavior-inline",
];

pub(crate) fn property(key: &str) -> String {
    if key.starts_with("--") {
        key.into()
    } else {
        camel_to_kebab(key)
    }
}
fn css_name(key: &str) -> String {
    if key.starts_with("--") {
        key.into()
    } else {
        key.to_ascii_lowercase()
    }
}
fn declarations(rt: &JsRuntime, n: NodeId) -> Vec<Declaration> {
    if let Some(items) = rt.doc.as_element(n).and_then(|e| e.cssom_style.as_ref()) {
        return items
            .iter()
            .map(|(p, v, imp)| Declaration {
                property: p.clone(),
                value: v.clone(),
                important: *imp,
            })
            .collect();
    }
    let raw = rt
        .doc
        .as_element(n)
        .and_then(|e| e.get_attr("style"))
        .unwrap_or_default();
    expand_declaration_list(parse_declarations(raw))
}
fn receiver(rt: &mut JsRuntime, t: &JsVal) -> Result<(NodeId, Option<i8>), JsVal> {
    if let JsVal::Object(id) = t {
        match rt.heap[id.0].kind {
            ObjectKind::DomStyle(n) => return Ok((n, None)),
            ObjectKind::ResolvedStyle(n, pseudo) => return Ok((n, Some(pseudo))),
            _ => {}
        }
    }
    Err(rt.throw_str("TypeError: invalid CSSStyleDeclaration receiver"))
}
pub(crate) fn read_only(rt: &mut JsRuntime) -> JsVal {
    crate::errors::dom(
        rt,
        "NoModificationAllowedError",
        "Computed styles are read-only",
        None,
    )
}

fn write_style(rt: &mut JsRuntime, n: NodeId, list: &[Declaration]) {
    let css_text = serialize_cssom_declarations(list);
    let override_decls = needs_cssom_override(list).then(|| {
        list.iter()
            .map(|d| (d.property.clone(), d.value.clone(), d.important))
            .collect()
    });
    rt.doc.set_cssom_style(n, &css_text, override_decls);
    rt.dom_mutated = true;
}

/// Specified value and priority of `canon`, letting longhands reset by `all` report the
/// `all` keyword only for real CSS properties.
fn specified(list: &[Declaration], canon: &str) -> (String, bool) {
    let known = !excluded_from_all(canon) && crate::web_apis::is_css_property_name(canon);
    property_value(list, canon, known)
}

pub(crate) fn update(rt: &mut JsRuntime, n: NodeId, k: &str, s: &str, priority: &str) {
    if k.is_empty() || k.contains([':', ';', '{', '}', '\0']) || k.contains(char::is_whitespace) {
        return;
    }
    let canon = if k.starts_with("--") {
        k
    } else {
        canonical_property_alias(k)
    };
    let mut list = declarations(rt, n);
    let prev = list.clone();
    if s.is_empty() {
        let old = remove_property_from_list(&mut list, canon);
        if old.is_empty()
            && list.len() == prev.len()
            && list
                .iter()
                .zip(prev.iter())
                .all(|(a, b)| {
                    a.property == b.property && a.value == b.value && a.important == b.important
                })
        {
            return;
        }
    } else {
        let important = priority.eq_ignore_ascii_case("important");
        if !priority.is_empty() && !important {
            return;
        }
        let mut values = parse_declarations(&format!("{canon}: {s}"));
        if values.len() != 1 || values[0].important || values[0].property != canon {
            return;
        }
        let mut value = values.remove(0);
        value.important = important;
        apply_declaration_to_list(&mut list, &value);
        if list.len() == prev.len()
            && list
                .iter()
                .zip(prev.iter())
                .all(|(a, b)| a.property == b.property && a.value == b.value && a.important == b.important)
        {
            return;
        }
    }
    write_style(rt, n, &list);
}
pub(crate) fn set(rt: &mut JsRuntime, n: NodeId, key: &str, v: &JsVal) {
    let text = if matches!(v, JsVal::Null) {
        String::new()
    } else {
        rt.val_to_string(v)
    };
    if key == "cssText" {
        let expanded = expand_declaration_list(parse_declarations(&text));
        write_style(rt, n, &expanded);
    } else if key != "length" && crate::vm::array::index(key).is_none() {
        update(rt, n, &property(key), &text, "")
    }
}
fn item(rt: &JsRuntime, n: NodeId, computed: bool, i: usize) -> Option<String> {
    if computed {
        RESOLVED.get(i).map(|s| s.to_string())
    } else {
        declared_property_names(&declarations(rt, n)).into_iter().nth(i)
    }
}
fn color(c: CssColor) -> String {
    if c.a == 255 {
        format!("rgb({}, {}, {})", c.r, c.g, c.b)
    } else {
        format!(
            "rgba({}, {}, {}, {})",
            c.r,
            c.g,
            c.b,
            (c.a as f32 * 1000. / 255.).round() / 1000.
        )
    }
}
fn px(n: f32) -> String {
    let r = (n * 1000.).round() / 1000.;
    let r = if r == 0.0 { 0.0 } else { r };
    format!("{r}px")
}
fn num_str(n: f32) -> String {
    let r = (n * 1000.).round() / 1000.;
    let r = if r == 0.0 { 0.0 } else { r };
    format!("{r}")
}
fn length(v: &LengthVal) -> String {
    match v {
        LengthVal::Math(m) => m.css_text(),
        LengthVal::Auto => "auto".into(),
        LengthVal::None => "none".into(),
        LengthVal::Px(n) => px(*n),
        LengthVal::Ch { fallback, .. } => px(*fallback),
        LengthVal::Percent(p) => format!("{}%", num_str(*p)),
        LengthVal::Calc { px: n, percent: p } => {
            if *n >= 0.0 {
                format!("calc({}% + {})", num_str(*p), px(*n))
            } else {
                format!("calc({}% - {})", num_str(*p), px(-*n))
            }
        }
    }
}
fn format_grid_tracks(tracks: &[GridTrack], names: &[Vec<String>], empty: &str) -> String {
    if matches!(tracks, [GridTrack::Subgrid]) {
        let mut out = String::from("subgrid");
        for names in names {
            out.push_str(" [");
            out.push_str(&names.iter().map(|s| ferrum_css::values::serialize_css_ident(s))
                .collect::<Vec<_>>().join(" "));
            out.push(']');
        }
        return out;
    }
    if tracks.is_empty() {
        return empty.to_owned();
    }
    let mut parts = Vec::with_capacity(tracks.len() * 2 + 1);
    for (i, t) in tracks.iter().enumerate() {
        if let Some(nlist) = names.get(i)
            && !nlist.is_empty()
        {
            let serialized = nlist
                .iter()
                .map(|s| ferrum_css::values::serialize_css_ident(s))
                .collect::<Vec<_>>()
                .join(" ");
            parts.push(format!("[{serialized}]"));
        }
        parts.push(t.css_text());
    }
    if let Some(nlist) = names.get(tracks.len())
        && !nlist.is_empty()
    {
        let serialized = nlist
            .iter()
            .map(|s| ferrum_css::values::serialize_css_ident(s))
            .collect::<Vec<_>>()
            .join(" ");
        parts.push(format!("[{serialized}]"));
    }
    parts.join(" ")
}
fn bg_pos(pos: ferrum_css::BgPos) -> String {
    match pos {
        ferrum_css::BgPos::Ratio(r) => {
            let pct = (r * 100. * 1000.).round() / 1000.;
            if pct == 0. { "0%".into() } else { format!("{pct}%") }
        }
        ferrum_css::BgPos::Px(x) => px(x),
        ferrum_css::BgPos::Calc { px: n, ratio } => {
            let pct = (ratio * 100. * 1000.).round() / 1000.;
            format!("calc({pct}% + {})", px(n))
        }
    }
}
fn box_shadows(list: &[ferrum_css::BoxShadow], current: CssColor) -> String {
    if list.is_empty() {
        return "none".into();
    }
    list.iter()
        .map(|sh| {
            let mut s = format!(
                "{} {} {} {} {}",
                color(if sh.current_color { current } else { sh.color }),
                px(sh.offset_x),
                px(sh.offset_y),
                px(sh.blur),
                px(sh.spread)
            );
            if sh.inset {
                s.push_str(" inset");
            }
            s
        })
        .collect::<Vec<_>>()
        .join(", ")
}
fn svg_paint(paint: ferrum_css::style::SvgPaint, current: CssColor, default_black: bool) -> String {
    match paint {
        ferrum_css::style::SvgPaint::Color(c) => {
            if c.a == 0 && c.r == 0 && c.g == 0 && c.b == 0 {
                "none".into()
            } else {
                color(c)
            }
        }
        ferrum_css::style::SvgPaint::CurrentColor => color(current),
        ferrum_css::style::SvgPaint::Unspecified => {
            if default_black {
                color(CssColor::BLACK)
            } else {
                "none".into()
            }
        }
    }
}
fn keyword<T: std::fmt::Debug>(name: T) -> String {
    let s = format!("{name:?}");
    match s.as_str() {
        "Nowrap" => "nowrap".into(),
        "PreWrap" => "pre-wrap".into(),
        _ => camel_to_kebab(&s).trim_start_matches('-').into(),
    }
}
fn is_layout_independent_computed_prop(k: &str) -> bool {
    matches!(
        k,
        "display"
            | "visibility"
            | "opacity"
            | "color"
            | "background-color"
            | "background-image"
            | "position"
            | "float"
            | "clear"
            | "z-index"
            | "overflow"
            | "overflow-x"
            | "overflow-y"
            | "scrollbar-width"
            | "scrollbar-color"
            | "scrollbar-gutter"
            | "color-scheme"
            | "backdrop-filter"
            | "cursor"
            | "pointer-events"
            | "box-sizing"
            | "direction"
            | "unicode-bidi"
            | "white-space"
            | "text-wrap"
            | "text-wrap-mode"
            | "text-wrap-style"
            | "text-align"
            | "text-transform"
            | "text-overflow"
            | "font-family"
            | "font-weight"
            | "font-style"
            | "flex-direction"
            | "flex-wrap"
            | "justify-content"
            | "align-items"
            | "align-content"
            | "align-self"
            | "border-top-style"
            | "border-right-style"
            | "border-bottom-style"
            | "border-left-style"
            | "border-top-color"
            | "border-right-color"
            | "border-bottom-color"
            | "border-left-color"
            | "outline-style"
            | "outline-color"
            | "content"
            | "fill"
            | "stroke"
            | "fill-opacity"
            | "stroke-opacity"
            | "transition"
            | "transition-property"
            | "transition-duration"
            | "transition-timing-function"
            | "transition-delay"
            | "animation"
            | "animation-name"
            | "animation-duration"
            | "animation-timing-function"
            | "animation-delay"
            | "animation-iteration-count"
            | "animation-direction"
            | "animation-fill-mode"
            | "animation-play-state"
            | "animation-timeline"
            | "animation-range"
            | "animation-range-start"
            | "animation-range-end"
            | "scroll-timeline"
            | "scroll-timeline-axis"
            | "scroll-timeline-name"
            | "view-timeline"
            | "view-timeline-axis"
            | "view-timeline-inset"
            | "view-timeline-name"
            | "view-transition-name"
            | "view-transition-class"
    )
}

pub(crate) fn resolved(rt: &mut JsRuntime, n: NodeId, pseudo: i8, k: &str) -> String {
    let needs_layout_box = k.starts_with("margin") || k.starts_with("padding") || matches!(
        k,
        "width"
            | "height"
            | "top"
            | "right"
            | "bottom"
            | "left"
            | "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "grid-template-columns"
            | "grid-template-rows"
    );
    if needs_layout_box {
        rt.flush_element_layout(n);
    } else if is_layout_independent_computed_prop(k) {
        rt.flush_element_style_only(n);
    } else {
        rt.flush_element_style(n);
    }
    let animated_style = if rt.has_active_animation_targets() && matches!(pseudo, -1 | 0 | 1) {
        rt.sample_node_animation_for_pseudo(n, pseudo)
    } else {
        None
    };
    let fallback = if animated_style.is_some() || rt.view.styles.contains_key(&n) {
        None
    } else if rt.doc.as_element(n).is_some() {
        crate::web_apis::compute_element_style_for_js(rt, n)
    } else {
        None
    };
    // If a document exceeded its layout-read budget in this task, retain
    // CSS initial values instead of returning an invalid empty dimension.
    let initial;
    let style = if let Some(style) = animated_style
        .as_ref()
        .or_else(|| rt.view.styles.get(&n))
        .or(fallback.as_ref())
    {
        style
    }else if rt.doc.composed_root(n)==rt.doc.root(){
        initial=ferrum_css::ComputedStyle::default();
        &initial
    }else{
        return String::new();
    };
    if k == "content" && pseudo != 0 {
        if matches!(pseudo, 2 | 3 | 4) {
            return "normal".into();
        }
        let content = if pseudo < 0 {
            &style.before_content
        } else {
            &style.after_content
        };
        return content
            .as_ref()
            .map(|v| format!("{v:?}"))
            .unwrap_or_else(|| "none".into());
    }
    let pseudo_fallback;
    let s = match pseudo {
        -1 => style.before_block.as_deref().unwrap_or(style),
        1 => style.after_block.as_deref().unwrap_or(style),
        2 => style.placeholder.as_deref().unwrap_or(style),
        3 => match style.first_letter.as_deref() {
            Some(fl) => fl,
            None => {
                let mut fb = ferrum_css::ComputedStyle::inherit_from(style);
                fb.display = ferrum_css::Display::Inline;
                pseudo_fallback = fb;
                &pseudo_fallback
            }
        },
        4 => match style.first_line.as_deref() {
            Some(fl) => fl,
            None => {
                let mut fb = ferrum_css::ComputedStyle::inherit_from(style);
                fb.display = ferrum_css::Display::Inline;
                pseudo_fallback = fb;
                &pseudo_fallback
            }
        },
        _ => style,
    };
    if k.starts_with("--") {
        return s.custom_props.get(k).unwrap_or("").to_owned();
    }
    // The specified declaration retains its unit. Only computed dimensions
    // use the selected font, with the same advance as intrinsic layout.
    let mut resolved_sizes;
    let s = if matches!(k, "width" | "inline-size" | "height" | "block-size"
        | "min-width" | "min-inline-size" | "max-width" | "max-inline-size"
        | "min-height" | "min-block-size" | "max-height" | "max-block-size"
        | "max-size" | "flex-basis" | "flex")
        && ferrum_layout::layout::has_ch_dimensions(s)
    {
        resolved_sizes = s.clone();
        ferrum_layout::layout::resolve_ch_dimensions(&mut rt.fonts, &mut resolved_sizes);
        &resolved_sizes
    } else {
        s
    };
    let has_box = pseudo == 0
        && !matches!(s.display, ferrum_css::Display::None | ferrum_css::Display::Contents);
    let metrics = if has_box { rt.view.boxes.get(&n) } else { None };
    let (width, height) = if has_box {
        rt.node_bounds
            .get(&n)
            .map(|r| (r.2, r.3))
            .unwrap_or_default()
    } else {
        (0.0, 0.0)
    };
    let parent_width = rt.doc.nodes[n.0]
        .parent
        .and_then(|p| rt.view.boxes.get(&p))
        .map_or(rt.viewport_size.0, |m| m.content_width);
    let is_flex_or_grid_item = pseudo == 0
        && !matches!(
            s.position,
            ferrum_css::Position::Absolute | ferrum_css::Position::Fixed
        )
        && rt
            .doc
            .nodes
            .get(n.0)
            .and_then(|node| node.parent)
            .and_then(|p| rt.view.styles.get(&p))
            .is_some_and(|parent| {
                matches!(
                    parent.display,
                    ferrum_css::Display::Flex
                        | ferrum_css::Display::InlineFlex
                        | ferrum_css::Display::Grid
                        | ferrum_css::Display::InlineGrid
                )
            });
    let spacing = |v: &LengthVal| {
        if !has_box {
            length(v)
        } else {
            px(v.resolve_or(parent_width, 0.))
        }
    };
    let margin = |v: &LengthVal, edge: fn(ferrum_layout::EdgeSizes) -> f32| {
        if !has_box {
            length(v)
        } else if pseudo == 0 && v.is_auto() && let Some(m) = metrics {
            px(edge(m.margin))
        } else {
            px(v.resolve_or(parent_width, 0.))
        }
    };
    let vertical_writing = s.writing_mode.is_vertical();
    let phys_side = |block: bool, start: bool| -> &'static str {
        match (block, vertical_writing) {
            (false, false) => {
                if s.direction_rtl {
                    if start { "right" } else { "left" }
                } else if start {
                    "left"
                } else {
                    "right"
                }
            }
            (false, true) => {
                if s.direction_rtl {
                    if start { "bottom" } else { "top" }
                } else if start {
                    "top"
                } else {
                    "bottom"
                }
            }
            (true, false) => {
                if start { "top" } else { "bottom" }
            }
            (true, true) => {
                if s.writing_mode.block_rtl() {
                    if start { "right" } else { "left" }
                } else if start {
                    "left"
                } else {
                    "right"
                }
            }
        }
    };
    let margin_at = |side: &str| -> String {
        match side {
            "top" => margin(&s.margin_top, |m| m.top),
            "right" => margin(&s.margin_right, |m| m.right),
            "bottom" => margin(&s.margin_bottom, |m| m.bottom),
            _ => margin(&s.margin_left, |m| m.left),
        }
    };
    let padding_at = |side: &str| -> String {
        match side {
            "top" => spacing(&s.padding_top),
            "right" => spacing(&s.padding_right),
            "bottom" => spacing(&s.padding_bottom),
            _ => spacing(&s.padding_left),
        }
    };
    let inset_at = |side: &str| -> String {
        match side {
            "top" => length(&s.top),
            "right" => length(&s.right),
            "bottom" => length(&s.bottom),
            _ => length(&s.left),
        }
    };
    if let Some(motion_val) =
        ferrum_css::motion::Declarations::computed_property(s.motion.as_deref(), k)
    {
        return motion_val;
    }
    let intrinsic_control_size = if pseudo == 0 && metrics.is_none() {
        rt.doc.as_element(n).and_then(|e| match e.tag_name.as_str() {
            "progress" => Some((10.0_f32, 1.0_f32)),
            "meter" => Some((5.0_f32, 1.0_f32)),
            _ => None,
        })
    } else {
        None
    };
    match k {
        "display" => s.display.css_text().to_owned(),
        "appearance" | "-webkit-appearance" | "-moz-appearance" => {
            let tag = rt
                .doc
                .as_element(n)
                .map(|e| e.tag_name.as_str())
                .unwrap_or("");
            let declared = || {
                declarations(rt, n)
                    .into_iter()
                    .find(|d| {
                        matches!(
                            d.property.as_str(),
                            "appearance" | "-webkit-appearance" | "-moz-appearance"
                        )
                    })
                    .map(|d| s.custom_props.substitute(&d.value).into_owned())
            };
            match tag {
                "progress" | "meter" => {
                    if s.appearance_none { "none" } else { "auto" }.into()
                }
                "output" => "none".into(),
                "button" | "input" | "select" | "textarea" => {
                    if s.appearance_none {
                        "none".into()
                    } else {
                        declared().unwrap_or_else(|| "auto".into())
                    }
                }
                _ => {
                    if s.appearance_none {
                        "none".into()
                    } else {
                        declared().unwrap_or_else(|| "none".into())
                    }
                }
            }
        }
        "reading-flow" => keyword(s.reading_flow),
        "reading-order" => s.reading_order.to_string(),
        "direction" => if s.direction_rtl { "rtl" } else { "ltr" }.into(),
        "unicode-bidi" => s.unicode_bidi.css().to_owned(),
        "position" => keyword(s.position),
        "float" => keyword(s.float),
        "clear" => keyword(s.clear),
        "white-space" => keyword(s.white_space),
        "text-wrap-mode" => if s.white_space.allows_wrap() { "wrap" } else { "nowrap" }.into(),
        "text-wrap-style" => if s.text_wrap_balance { "balance" } else { "auto" }.into(),
        "text-wrap" => ferrum_css::shorthand::serialize_text_wrap(
            s.white_space.allows_wrap(), s.text_wrap_balance,
        ).into(),
        "word-break" => s.word_break.css().to_owned(),
        "overflow-wrap" | "word-wrap" => s.overflow_wrap.css().to_owned(),
        "hyphens" => s.hyphens.css().to_owned(),
        "line-break" => s.line_break.css().to_owned(),
        "writing-mode" | "-webkit-writing-mode" | "webkit-writing-mode" => {
            s.writing_mode.css_text().to_owned()
        }
        "text-orientation" => s.text_orientation.css().to_owned(),
        "scroll-snap-type" => s.scroll_snap_type.css_text(),
        "scroll-snap-align" => {
            let block = s.scroll_snap_align_block.css();
            let inline = s.scroll_snap_align_inline.css();
            if block == inline {
                block.to_owned()
            } else {
                format!("{block} {inline}")
            }
        }
        "scroll-snap-stop" => {
            if s.scroll_snap_stop_always { "always" } else { "normal" }.to_owned()
        }
        "scroll-padding-top" => length(&s.scroll_padding_top),
        "scroll-padding-right" => length(&s.scroll_padding_right),
        "scroll-padding-bottom" => length(&s.scroll_padding_bottom),
        "scroll-padding-left" => length(&s.scroll_padding_left),
        "scroll-padding-block-start" | "scroll-padding-block-end" => {
            let side = phys_side(true, k.ends_with("-start"));
            length(match side {
                "top" => &s.scroll_padding_top,
                "right" => &s.scroll_padding_right,
                "bottom" => &s.scroll_padding_bottom,
                _ => &s.scroll_padding_left,
            })
        }
        "scroll-padding-inline-start" | "scroll-padding-inline-end" => {
            let side = phys_side(false, k.ends_with("-start"));
            length(match side {
                "top" => &s.scroll_padding_top,
                "right" => &s.scroll_padding_right,
                "bottom" => &s.scroll_padding_bottom,
                _ => &s.scroll_padding_left,
            })
        }
        "scroll-padding" => ferrum_css::shorthand::serialize_box_4(
            &length(&s.scroll_padding_top),
            &length(&s.scroll_padding_right),
            &length(&s.scroll_padding_bottom),
            &length(&s.scroll_padding_left),
        ),
        "scroll-padding-block" | "scroll-padding-inline" => {
            let block = k.ends_with("-block");
            let a_side = phys_side(block, true);
            let b_side = phys_side(block, false);
            let pick = |side: &str| -> String {
                length(match side {
                    "top" => &s.scroll_padding_top,
                    "right" => &s.scroll_padding_right,
                    "bottom" => &s.scroll_padding_bottom,
                    _ => &s.scroll_padding_left,
                })
            };
            let (a, b) = (pick(a_side), pick(b_side));
            if a == b { a } else { format!("{a} {b}") }
        }
        "scroll-margin-top" => px(s.scroll_margin_top),
        "scroll-margin-right" => px(s.scroll_margin_right),
        "scroll-margin-bottom" => px(s.scroll_margin_bottom),
        "scroll-margin-left" => px(s.scroll_margin_left),
        "scroll-margin-block-start" | "scroll-margin-block-end" => {
            let side = phys_side(true, k.ends_with("-start"));
            px(match side {
                "top" => s.scroll_margin_top,
                "right" => s.scroll_margin_right,
                "bottom" => s.scroll_margin_bottom,
                _ => s.scroll_margin_left,
            })
        }
        "scroll-margin-inline-start" | "scroll-margin-inline-end" => {
            let side = phys_side(false, k.ends_with("-start"));
            px(match side {
                "top" => s.scroll_margin_top,
                "right" => s.scroll_margin_right,
                "bottom" => s.scroll_margin_bottom,
                _ => s.scroll_margin_left,
            })
        }
        "scroll-margin" => ferrum_css::shorthand::serialize_box_4(
            &px(s.scroll_margin_top),
            &px(s.scroll_margin_right),
            &px(s.scroll_margin_bottom),
            &px(s.scroll_margin_left),
        ),
        "scroll-margin-block" | "scroll-margin-inline" => {
            let block = k.ends_with("-block");
            let a_side = phys_side(block, true);
            let b_side = phys_side(block, false);
            let pick = |side: &str| -> String {
                px(match side {
                    "top" => s.scroll_margin_top,
                    "right" => s.scroll_margin_right,
                    "bottom" => s.scroll_margin_bottom,
                    _ => s.scroll_margin_left,
                })
            };
            let (a, b) = (pick(a_side), pick(b_side));
            if a == b { a } else { format!("{a} {b}") }
        }
        "overscroll-behavior" => {
            let x = s.overscroll_behavior_x.css();
            let y = s.overscroll_behavior_y.css();
            if x == y { x.to_owned() } else { format!("{x} {y}") }
        }
        "overscroll-behavior-x" => s.overscroll_behavior_x.css().to_owned(),
        "overscroll-behavior-y" => s.overscroll_behavior_y.css().to_owned(),
        "overscroll-behavior-block" => {
            if vertical_writing {
                s.overscroll_behavior_x.css().to_owned()
            } else {
                s.overscroll_behavior_y.css().to_owned()
            }
        }
        "overscroll-behavior-inline" => {
            if vertical_writing {
                s.overscroll_behavior_y.css().to_owned()
            } else {
                s.overscroll_behavior_x.css().to_owned()
            }
        }
        "visibility" => if s.visibility_hidden {
            "hidden"
        } else {
            "visible"
        }
        .into(),
        "z-index" => {
            if s.has_z_index {
                s.z_index.to_string()
            } else {
                "auto".into()
            }
        }
        "font-size" => px(s.font_size),
        "font-family" => s.font_family.clone(),
        "font-weight" => s.font_weight.to_string(),
        "font-variation-settings" => s.font_features.variations.css(),
        "font-stretch" | "font-width" => format!("{}%",f32::from(s.font_features.stretch.unwrap_or(1000))/10.),
        "font-kerning" => match s.font_features.kerning {
            None => "auto", Some(false) => "none", Some(true) => "normal",
        }.into(),
        "font-variant-ligatures" => match s.font_features.common {
            None => "normal", Some(false) => "no-common-ligatures", Some(true) => "common-ligatures",
        }.into(),
        "font-style" => if s.italic { "italic" } else { "normal" }.into(),
        "line-height" if s.has_normal_line_height() => "normal".into(),
        "line-height" => px(s.line_height),
        "letter-spacing" => {
            if s.letter_spacing == 0. {
                "normal".into()
            } else {
                px(s.letter_spacing)
            }
        }
        "opacity" => s.opacity.to_string(),
        "fill" => s
            .vector_style()
            .fill_url
            .clone()
            .unwrap_or_else(|| svg_paint(s.fill, s.color, true)),
        "stroke" => s
            .vector_style()
            .stroke_url
            .clone()
            .unwrap_or_else(|| svg_paint(s.stroke, s.color, false)),
        "fill-opacity" => s.vector_style().fill_opacity.unwrap_or(1.).to_string(),
        "stroke-opacity" => s.vector_style().stroke_opacity.unwrap_or(1.).to_string(),
        "stroke-width" => s.vector_style().stroke_width.as_ref().map(length).unwrap_or_else(|| "1px".into()),
        "stroke-linecap" => s.vector_style().stroke_linecap.unwrap_or("butt").into(),
        "stroke-dashoffset" => s
            .vector_style()
            .stroke_dashoffset
            .as_ref()
            .map(length)
            .unwrap_or_else(|| "0px".into()),
        "stroke-dasharray" => match s.vector_style().stroke_dasharray.as_deref() {
            Some(list) if !list.is_empty() => list.iter().map(length).collect::<Vec<_>>().join(", "),
            _ => "none".into(),
        },
        "fill-rule" => s.vector_style().fill_rule.unwrap_or("nonzero").into(),
        "text-anchor" => s.vector_style().text_anchor.unwrap_or("start").into(),
        "dominant-baseline" => s.vector_style().dominant_baseline.unwrap_or("auto").into(),
        "column-count" if s.multicol.count != 0 => s.multicol.count.to_string(),
        "column-count" => "auto".into(),
        "column-width" => s.multicol.width.map(px).unwrap_or_else(|| "auto".into()),
        "column-fill" => if s.multicol.fill_auto { "auto" } else { "balance" }.into(),
        "color" => color(s.color),
        "outline-color" => color(s.outline_color.unwrap_or(s.color)),
        "background-color" => color(s.background_color),
        "background-image" => s
            .background_image_url
            .as_ref()
            .map(|src| format!("url(\"{src}\")"))
            .unwrap_or_else(|| "none".into()),
        "background-position" => {
            if !s.background_layers.is_empty() {
                s.background_layers
                    .iter()
                    .map(|l| format!("{} {}", bg_pos(l.pos_x), bg_pos(l.pos_y)))
                    .collect::<Vec<_>>()
                    .join(", ")
            } else {
                format!("{} {}", bg_pos(s.background_pos_x), bg_pos(s.background_pos_y))
            }
        }
        "background-position-x" => {
            if !s.background_layers.is_empty() {
                s.background_layers
                    .iter()
                    .map(|l| bg_pos(l.pos_x))
                    .collect::<Vec<_>>()
                    .join(", ")
            } else {
                bg_pos(s.background_pos_x)
            }
        }
        "background-position-y" => {
            if !s.background_layers.is_empty() {
                s.background_layers
                    .iter()
                    .map(|l| bg_pos(l.pos_y))
                    .collect::<Vec<_>>()
                    .join(", ")
            } else {
                bg_pos(s.background_pos_y)
            }
        }
        "box-shadow" | "-webkit-box-shadow" | "webkit-box-shadow" => {
            box_shadows(&s.box_shadows, s.color)
        }
        "filter" | "-webkit-filter" | "webkit-filter" => {
            ferrum_css::effects::css_text(s.filters.as_ref())
        }
        "backdrop-filter" | "-webkit-backdrop-filter" | "webkit-backdrop-filter" => {
            ferrum_css::effects::css_text(s.backdrop_filters.as_ref())
        }
        "color-scheme" => s.color_scheme.css_text().to_owned(),
        "clip-path" | "-webkit-clip-path" | "webkit-clip-path" => s
            .clip_path
            .as_deref()
            .map(|cp| cp.css_text())
            .unwrap_or_else(|| "none".into()),
        "text-align" => s.text_align.css_text().to_owned(),
        "vertical-align" => match &s.vertical_align {
            ferrum_css::VerticalAlign::Offset(ferrum_css::LengthVal::Percent(p)) => format!("{p}%"),
            ferrum_css::VerticalAlign::Offset(v) => px(v.resolve_or(s.line_height,0.)),
            v => keyword(v),
        },
        "text-transform" => keyword(s.text_transform),
        "text-overflow" => if s.text_overflow_ellipsis {
            "ellipsis"
        } else {
            "clip"
        }
        .into(),
        "cursor" => s.cursor.clone(),
        "pointer-events" => if s.pointer_events_none {
            "none"
        } else {
            "auto"
        }
        .into(),
        "box-sizing" => keyword(s.box_sizing),
        "width"
            if intrinsic_control_size.is_some()
                && s.width.is_auto()
                && s.width_intrinsic == ferrum_css::IntrinsicSize::None =>
        {
            px(s.font_size * intrinsic_control_size.unwrap().0)
        }
        "height"
            if intrinsic_control_size.is_some()
                && s.height.is_auto()
                && s.height_intrinsic == ferrum_css::IntrinsicSize::None =>
        {
            px(s.font_size * intrinsic_control_size.unwrap().1)
        }
        "width" if metrics.is_some() && pseudo == 0 => {
            px(if s.box_sizing == BoxSizing::BorderBox {
                width
            } else {
                metrics.unwrap().content_width
            })
        }
        "height" if metrics.is_some() && pseudo == 0 => {
            px(if s.box_sizing == BoxSizing::BorderBox {
                height
            } else {
                metrics.unwrap().content_height
            })
        }
        "width" => s.format_sizing_prop("width", &s.width, s.width_intrinsic),
        "height" => s.format_sizing_prop("height", &s.height, s.height_intrinsic),
        "inline-size" | "block-size" => {
            let physical_width = (k == "inline-size") != vertical_writing;
            if physical_width {
                if intrinsic_control_size.is_some()
                    && s.width.is_auto()
                    && s.width_intrinsic == ferrum_css::IntrinsicSize::None
                {
                    px(s.font_size * intrinsic_control_size.unwrap().0)
                } else if metrics.is_some() && pseudo == 0 {
                    px(if s.box_sizing == BoxSizing::BorderBox {
                        width
                    } else {
                        metrics.unwrap().content_width
                    })
                } else {
                    s.format_sizing_prop("width", &s.width, s.width_intrinsic)
                }
            } else if intrinsic_control_size.is_some()
                && s.height.is_auto()
                && s.height_intrinsic == ferrum_css::IntrinsicSize::None
            {
                px(s.font_size * intrinsic_control_size.unwrap().1)
            } else if metrics.is_some() && pseudo == 0 {
                px(if s.box_sizing == BoxSizing::BorderBox {
                    height
                } else {
                    metrics.unwrap().content_height
                })
            } else {
                s.format_sizing_prop("height", &s.height, s.height_intrinsic)
            }
        }
        "min-width" | "min-height" | "min-inline-size" | "min-block-size" => {
            let physical_width = match k {
                "min-width" => true,
                "min-height" => false,
                "min-inline-size" => !vertical_writing,
                _ => vertical_writing,
            };
            if physical_width {
                if s.min_width == LengthVal::Auto
                    && s.min_width_intrinsic == ferrum_css::IntrinsicSize::None
                {
                    if is_flex_or_grid_item { "auto".into() } else { "0px".into() }
                } else {
                    s.format_sizing_prop("min-width", &s.min_width, s.min_width_intrinsic)
                }
            } else if s.min_height == LengthVal::Auto
                && s.min_height_intrinsic == ferrum_css::IntrinsicSize::None
            {
                if is_flex_or_grid_item { "auto".into() } else { "0px".into() }
            } else {
                s.format_sizing_prop("min-height", &s.min_height, s.min_height_intrinsic)
            }
        }
        "max-width" | "max-height" | "max-inline-size" | "max-block-size" => {
            let physical_width = match k {
                "max-width" => true,
                "max-height" => false,
                "max-inline-size" => !vertical_writing,
                _ => vertical_writing,
            };
            if physical_width {
                s.format_sizing_prop("max-width", &s.max_width, s.max_width_intrinsic)
            } else {
                s.format_sizing_prop("max-height", &s.max_height, s.max_height_intrinsic)
            }
        }
        "max-size" => {
            let mw = s.format_sizing_prop("max-width", &s.max_width, s.max_width_intrinsic);
            let mh = s.format_sizing_prop("max-height", &s.max_height, s.max_height_intrinsic);
            if mw == mh { mw } else { format!("{mw} {mh}") }
        }
        "top" => length(&s.top),
        "bottom" => length(&s.bottom),
        "left" => length(&s.left),
        "right" => length(&s.right),
        "inset-block-start" | "inset-block-end" => {
            inset_at(phys_side(true, k.ends_with("-start")))
        }
        "inset-inline-start" | "inset-inline-end" => {
            inset_at(phys_side(false, k.ends_with("-start")))
        }
        "inset" => ferrum_css::shorthand::serialize_box_4(
            &length(&s.top),
            &length(&s.right),
            &length(&s.bottom),
            &length(&s.left),
        ),
        "inset-block" | "inset-inline" => {
            let block = k == "inset-block";
            let a = inset_at(phys_side(block, true));
            let b = inset_at(phys_side(block, false));
            if a == b { a } else { format!("{a} {b}") }
        }
        "padding-left" => padding_at("left"),
        "padding-right" => padding_at("right"),
        "padding-top" => padding_at("top"),
        "padding-bottom" => padding_at("bottom"),
        "margin-left" => margin_at("left"),
        "margin-right" => margin_at("right"),
        "margin-top" => margin_at("top"),
        "margin-bottom" => margin_at("bottom"),
        "padding-block-start" | "padding-block-end" => {
            padding_at(phys_side(true, k.ends_with("-start")))
        }
        "padding-inline-start" | "padding-inline-end" => {
            padding_at(phys_side(false, k.ends_with("-start")))
        }
        "margin-block-start" | "margin-block-end" => {
            margin_at(phys_side(true, k.ends_with("-start")))
        }
        "margin-inline-start" | "margin-inline-end" => {
            margin_at(phys_side(false, k.ends_with("-start")))
        }
        "margin" => ferrum_css::shorthand::serialize_box_4(
            &margin(&s.margin_top, |m| m.top),
            &margin(&s.margin_right, |m| m.right),
            &margin(&s.margin_bottom, |m| m.bottom),
            &margin(&s.margin_left, |m| m.left),
        ),
        "padding" => ferrum_css::shorthand::serialize_box_4(
            &spacing(&s.padding_top),
            &spacing(&s.padding_right),
            &spacing(&s.padding_bottom),
            &spacing(&s.padding_left),
        ),
        "margin-block" | "padding-block" | "margin-inline" | "padding-inline" => {
            let margin_prop = k.starts_with("margin");
            let block = k.ends_with("-block");
            let a = if margin_prop {
                margin_at(phys_side(block, true))
            } else {
                padding_at(phys_side(block, true))
            };
            let b = if margin_prop {
                margin_at(phys_side(block, false))
            } else {
                padding_at(phys_side(block, false))
            };
            if a == b { a } else { format!("{a} {b}") }
        }
        "border-top-width" => px(s.border_top_width),
        "border-left-width" => px(s.border_left_width),
        "border-bottom-width" => px(s.border_bottom_width),
        "border-right-width" => px(s.border_right_width),
        "border-top-style" => s.border_styles[0].css().into(),
        "border-right-style" => s.border_styles[1].css().into(),
        "border-bottom-style" => s.border_styles[2].css().into(),
        "border-left-style" => s.border_styles[3].css().into(),
        "border-top-color" => color(s.border_top_color),
        "border-bottom-color" => color(s.border_bottom_color),
        "border-left-color" => color(s.border_left_color),
        "border-right-color" => color(s.border_right_color),
        "border-top" => format!(
            "{} {} {}",
            px(s.border_top_width),
            s.border_styles[0].css(),
            color(s.border_top_color)
        ),
        "border" => {
            let uniform = s.border_top_width == s.border_right_width
                && s.border_right_width == s.border_bottom_width
                && s.border_bottom_width == s.border_left_width
                && s.border_styles.iter().all(|st| *st == s.border_styles[0])
                && s.border_top_color == s.border_right_color
                && s.border_right_color == s.border_bottom_color
                && s.border_bottom_color == s.border_left_color;
            if uniform {
                format!(
                    "{} {} {}",
                    px(s.border_top_width),
                    s.border_styles[0].css(),
                    color(s.border_top_color)
                )
            } else {
                String::new()
            }
        }
        "border-right" => format!(
            "{} {} {}",
            px(s.border_right_width),
            s.border_styles[1].css(),
            color(s.border_right_color)
        ),
        "border-bottom" => format!(
            "{} {} {}",
            px(s.border_bottom_width),
            s.border_styles[2].css(),
            color(s.border_bottom_color)
        ),
        "border-left" => format!(
            "{} {} {}",
            px(s.border_left_width),
            s.border_styles[3].css(),
            color(s.border_left_color)
        ),
        "border-width" => ferrum_css::shorthand::serialize_box_4(
            &px(s.border_top_width),
            &px(s.border_right_width),
            &px(s.border_bottom_width),
            &px(s.border_left_width),
        ),
        "border-style" => ferrum_css::shorthand::serialize_box_4(
            s.border_styles[0].css(),
            s.border_styles[1].css(),
            s.border_styles[2].css(),
            s.border_styles[3].css(),
        ),
        "border-color" => ferrum_css::shorthand::serialize_box_4(
            &color(s.border_top_color),
            &color(s.border_right_color),
            &color(s.border_bottom_color),
            &color(s.border_left_color),
        ),
        "border-radius" => {
            let [a, b, c, d] = &s.border_radius_len;
            if a == b && b == c && c == d {
                length(a)
            } else if a == c && b == d {
                format!("{} {}", length(a), length(b))
            } else if b == d {
                format!("{} {} {}", length(a), length(b), length(c))
            } else {
                format!("{} {} {} {}", length(a), length(b), length(c), length(d))
            }
        }
        "border-top-left-radius" => length(&s.border_radius_len[0]),
        "border-top-right-radius" => length(&s.border_radius_len[1]),
        "border-bottom-right-radius" => length(&s.border_radius_len[2]),
        "border-bottom-left-radius" => length(&s.border_radius_len[3]),
        "order" => s.order.to_string(),
        "object-fit" => keyword(s.object_fit),
        "object-position" => format!("{} {}", length(&s.object_position[0]), length(&s.object_position[1])),
        "flex-grow" | "-webkit-flex-grow" => num_str(s.flex_grow),
        "flex-shrink" | "-webkit-flex-shrink" => num_str(s.flex_shrink),
        "flex-basis" | "-webkit-flex-basis" => {
            s.format_sizing_prop("flex-basis", &s.flex_basis, s.flex_basis_intrinsic)
        }
        "flex" | "-webkit-flex" => format!(
            "{} {} {}",
            num_str(s.flex_grow),
            num_str(s.flex_shrink),
            s.format_sizing_prop("flex-basis", &s.flex_basis, s.flex_basis_intrinsic)
        ),
        "container-type" => s.container_type.css().to_owned(),
        "container" | "container-name" => {
            let name = if s.container_name.is_empty() { "none" } else { &s.container_name };
            if k == "container" && s.container_type != ferrum_css::ContainerType::Normal {
                format!("{name} / {}", s.container_type.css())
            } else {
                name.to_owned()
            }
        }
        "flex-direction" | "-webkit-flex-direction" => keyword(s.flex_direction),
        "flex-wrap" | "-webkit-flex-wrap" => keyword(s.flex_wrap),
        "align-items" | "-webkit-align-items" => keyword(s.align_items),
        "justify-items" => keyword(s.justify_items),
        "place-items" => {
            let a = keyword(s.align_items);
            let j = keyword(s.justify_items);
            if a == j { a } else { format!("{a} {j}") }
        }
        "align-self" | "-webkit-align-self" => {
            s.align_self.map(keyword).unwrap_or_else(|| "auto".into())
        }
        "justify-self" => s.justify_self.map(keyword).unwrap_or_else(|| "auto".into()),
        "place-self" => {
            let a = s.align_self.map(keyword).unwrap_or_else(|| "auto".into());
            let j = s.justify_self.map(keyword).unwrap_or_else(|| "auto".into());
            if a == j { a } else { format!("{a} {j}") }
        }
        "justify-content" | "-webkit-justify-content" => keyword(s.justify_content),
        "align-content" | "-webkit-align-content" => keyword(s.align_content),
        "place-content" if s.align_content == s.justify_content => keyword(s.align_content),
        "place-content" => format!("{} {}", keyword(s.align_content), keyword(s.justify_content)),
        "flex-flow" | "-webkit-flex-flow" => {
            format!("{} {}", keyword(s.flex_direction), keyword(s.flex_wrap))
        }
        "column-gap" | "grid-column-gap" => {
            if s.column_gap_normal { "normal".into() } else { px(s.column_gap) }
        }
        "row-gap" | "grid-row-gap" => {
            if s.row_gap_normal { "normal".into() } else { px(s.row_gap) }
        }
        "gap" | "grid-gap" => {
            let row = if s.row_gap_normal { "normal".to_owned() } else { px(s.row_gap) };
            let column = if s.column_gap_normal { "normal".to_owned() } else { px(s.column_gap) };
            if row == column { row } else { format!("{row} {column}") }
        }
        "grid-auto-columns" => format_grid_tracks(&s.grid_auto_columns, &[], "auto"),
        "grid-auto-rows" => format_grid_tracks(&s.grid_auto_rows, &[], "auto"),
        "grid-template-columns" => {
            format_grid_tracks(&s.grid_template_columns, &s.grid_col_line_names, "none")
        }
        "grid-template-rows" => {
            format_grid_tracks(&s.grid_template_rows, &s.grid_row_line_names, "none")
        }
        "grid-auto-flow" => match (s.grid_auto_flow_column, s.grid_auto_flow_dense) {
            (true, true) => "column dense".into(),
            (true, false) => "column".into(),
            (false, true) => "dense".into(),
            (false, false) => "row".into(),
        },
        "grid-row-start" => s.grid_row.start.css_text(),
        "grid-row-end" => s.grid_row.end.css_text(),
        "grid-column-start" => s.grid_column.start.css_text(),
        "grid-column-end" => s.grid_column.end.css_text(),
        "grid-row" => s.grid_row.css_text(),
        "grid-column" => s.grid_column.css_text(),
        "grid-area" => ferrum_css::shorthand::serialize_grid_area(
            &s.grid_row.start.css_text(),
            &s.grid_column.start.css_text(),
            &s.grid_row.end.css_text(),
            &s.grid_column.end.css_text(),
        ),
        "overflow" if s.overflow_x != s.overflow_y => format!("{} {}",keyword(s.overflow_x),keyword(s.overflow_y)),
        "overflow" | "overflow-x" => keyword(s.overflow_x),
        "overflow-y" => keyword(s.overflow_y),
        "scrollbar-width" => keyword(s.scrollbar_width),
        "scrollbar-color" => match s.scrollbar_color {
            Some((thumb, track)) => format!("{} {}", color(thumb), color(track)),
            None => "auto".into(),
        },
        "scrollbar-gutter" => match s.scrollbar_gutter {
            ferrum_css::style::ScrollbarGutter::BothEdges => "stable both-edges".into(),
            ferrum_css::style::ScrollbarGutter::Stable => "stable".into(),
            ferrum_css::style::ScrollbarGutter::Auto => "auto".into(),
        },
        "transform" | "-webkit-transform" => s.transforms.css_transform(width, height),
        "transform-origin" | "-webkit-transform-origin" => {
            let (x, y) = s.transforms.pivot(width, height);
            format!("{} {}", px(x), px(y))
        }
        "view-transition-name" => s
            .view_transition_name
            .clone()
            .unwrap_or_else(|| "none".into()),
        "view-transition-class" => {
            if s.view_transition_class.is_empty() {
                "none".into()
            } else {
                s.view_transition_class.join(" ")
            }
        }
        "scroll-timeline-name" => format_timeline_names(&s.scroll_timeline_names),
        "view-timeline-name" => format_timeline_names(&s.view_timeline_names),
        "scroll-timeline-axis" => format_timeline_axes(&s.scroll_timeline_axes),
        "view-timeline-axis" => format_timeline_axes(&s.view_timeline_axes),
        "view-timeline-inset" => {
            if s.view_timeline_insets.is_empty() {
                "auto".into()
            } else {
                s.view_timeline_insets
                    .iter()
                    .map(|inset| inset.css_text())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        }
        "scroll-timeline" => {
            if s.scroll_timeline_names.is_empty() {
                "none".into()
            } else {
                s.scroll_timeline_names
                    .iter()
                    .enumerate()
                    .map(|(i, name)| match name {
                        Some(name) => {
                            let axis = if s.scroll_timeline_axes.is_empty() {
                                ferrum_css::timeline::TimelineAxis::Block
                            } else {
                                s.scroll_timeline_axes[i % s.scroll_timeline_axes.len()]
                            };
                            format!("{name} {}", axis.css_text())
                        }
                        None => "none".into(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        }
        "view-timeline" => {
            if s.view_timeline_names.is_empty() {
                "none".into()
            } else {
                s.view_timeline_names
                    .iter()
                    .enumerate()
                    .map(|(i, name)| match name {
                        Some(name) => {
                            let axis = if s.view_timeline_axes.is_empty() {
                                ferrum_css::timeline::TimelineAxis::Block
                            } else {
                                s.view_timeline_axes[i % s.view_timeline_axes.len()]
                            };
                            let mut out = format!("{name} {}", axis.css_text());
                            if !s.view_timeline_insets.is_empty() {
                                let inset = &s.view_timeline_insets[i % s.view_timeline_insets.len()];
                                if !inset.is_auto() {
                                    out.push(' ');
                                    out.push_str(&inset.css_text());
                                }
                            }
                            out
                        }
                        None => "none".into(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        }
        _ => declarations(rt, n)
            .into_iter()
            .find(|d| d.property == k)
            .map(|d| s.custom_props.substitute(&d.value).into_owned())
            .unwrap_or_default(),
    }
}

fn format_timeline_names(names: &[Option<String>]) -> String {
    if names.is_empty() {
        "none".into()
    } else {
        names
            .iter()
            .map(|n| n.as_deref().unwrap_or("none"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn format_timeline_axes(axes: &[ferrum_css::timeline::TimelineAxis]) -> String {
    if axes.is_empty() {
        "block".into()
    } else {
        axes.iter()
            .map(|a| a.css_text())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn read(rt: &mut JsRuntime, n: NodeId, pseudo: Option<i8>, key: &str) -> String {
    let canon = if key.starts_with("--") {
        key
    } else {
        canonical_property_alias(key)
    };
    if let Some(p) = pseudo {
        resolved(rt, n, p, canon)
    } else {
        specified(&declarations(rt, n), canon).0
    }
}
pub(crate) fn resolved_property_names() -> &'static [&'static str] {
    RESOLVED
}

pub(crate) fn inline_value(rt: &mut JsRuntime, n: NodeId, prop: &str) -> String {
    let canon = if prop.starts_with("--") {
        prop
    } else {
        canonical_property_alias(prop)
    };
    read(rt, n, None, canon)
}

pub(crate) fn computed_value(rt: &mut JsRuntime, n: NodeId, prop: &str) -> String {
    let canon = if prop.starts_with("--") {
        prop
    } else {
        canonical_property_alias(prop)
    };
    resolved(rt, n, 0, canon)
}

pub(crate) fn inline_property_names(rt: &mut JsRuntime, n: NodeId) -> Vec<String> {
    declared_property_names(&declarations(rt, n))
}

pub(crate) fn computed_custom_property_names(rt: &mut JsRuntime, n: NodeId) -> Vec<String> {
    rt.flush_element_style(n);
    if let Some(st) = rt.view.styles.get(&n) {
        return st.custom_props.keys().into_iter().map(str::to_owned).collect();
    }
    if let Some(st) = crate::web_apis::compute_element_style_for_js(rt, n) {
        return st.custom_props.keys().into_iter().map(str::to_owned).collect();
    }
    Vec::new()
}

pub(crate) fn get(rt: &mut JsRuntime, n: NodeId, pseudo: Option<i8>, key: &str) -> Option<JsVal> {
    let computed = pseudo.is_some();
    match key {
        "length" => {
            return Some(JsVal::Number(if computed {
                RESOLVED.len()
            } else {
                declared_property_names(&declarations(rt, n)).len()
            } as f64));
        }
        "cssText" => {
            return Some(JsVal::str(if computed {
                String::new()
            } else {
                serialize_cssom_declarations(&declarations(rt, n))
            }));
        }
        "parentRule" => return Some(JsVal::Null),
        "constructor"
        | "getPropertyValue"
        | "getPropertyPriority"
        | "removeProperty"
        | "setProperty"
        | "item"
        | "toString"
        | "valueOf" => return None,
        _ => {}
    }
    if let Some(i) = crate::vm::array::index(key) {
        return Some(
            item(rt, n, computed, i)
                .map(JsVal::str)
                .unwrap_or(JsVal::Undefined),
        );
    }
    let k = property(key);
    let value = read(rt, n, pseudo, &k);
    if value.is_empty() && !crate::web_apis::is_css_property_name(key) {
        None
    } else {
        Some(JsVal::str(value))
    }
}

pub(crate) fn install(rt: &mut JsRuntime) {
    rt.set_global_fn("getComputedStyle", |rt, _, args| {
        let Some(n) = args
            .first()
            .and_then(|v| unwrap_dom_node(rt, v))
            .filter(|n| rt.doc.as_element(*n).is_some())
        else {
            return Err(rt.throw_str("TypeError: getComputedStyle requires an Element"));
        };
        let pseudo = match args
            .get(1)
            .filter(|v| !matches!(v, JsVal::Null | JsVal::Undefined))
            .map(|v| rt.val_to_string(v).to_ascii_lowercase())
            .as_deref()
        {
            Some("::before" | ":before") => -1,
            Some("::after" | ":after") => 1,
            Some("::placeholder" | "::-webkit-input-placeholder" | "::-moz-placeholder") => 2,
            Some("::first-letter" | ":first-letter") => 3,
            Some("::first-line" | ":first-line") => 4,
            _ => 0,
        };
        let proto = rt.dom_interfaces["CSSStyleDeclaration"];
        Ok(JsVal::Object(rt.alloc_obj(
            Some(proto),
            ObjectKind::ResolvedStyle(n, pseudo),
        )))
    });
    let proto = rt.dom_interfaces["CSSStyleDeclaration"];
    rt.set_native_method(proto, "item", |rt, t, a| {
        let (n, p) = receiver(rt, &t)?;
        let i = a.first().map(JsVal::to_u32).unwrap_or(0) as usize;
        Ok(JsVal::str(item(rt, n, p.is_some(), i).unwrap_or_default()))
    });
    rt.set_native_method(proto, "getPropertyValue", |rt, t, a| {
        let (n, p) = receiver(rt, &t)?;
        let k = css_name(&rt.val_to_string(a.first().unwrap_or(&JsVal::Undefined)));
        Ok(JsVal::str(read(rt, n, p, &k)))
    });
    rt.set_native_method(proto, "getPropertyPriority", |rt, t, a| {
        let (n, p) = receiver(rt, &t)?;
        let k = css_name(&rt.val_to_string(a.first().unwrap_or(&JsVal::Undefined)));
        let canon = if k.starts_with("--") {
            k.as_str()
        } else {
            canonical_property_alias(&k)
        };
        let imp = p.is_none() && specified(&declarations(rt, n), canon).1;
        Ok(JsVal::str(if imp { "important" } else { "" }))
    });
    rt.set_native_method(proto, "setProperty", |rt, t, args| {
        let (n, p) = receiver(rt, &t)?;
        if p.is_some() {
            return Err(read_only(rt));
        }
        let k = css_name(&rt.val_to_string(args.first().unwrap_or(&JsVal::Undefined)));
        let value = args
            .get(1)
            .filter(|v| !matches!(v, JsVal::Null))
            .map(|v| rt.val_to_string(v))
            .unwrap_or_default();
        let priority = args
            .get(2)
            .filter(|v| !matches!(v, JsVal::Null | JsVal::Undefined))
            .map(|v| rt.val_to_string(v))
            .unwrap_or_default();
        update(rt, n, &k, &value, &priority);
        Ok(JsVal::Undefined)
    });
    rt.set_native_method(proto, "removeProperty", |rt, t, args| {
        let (n, p) = receiver(rt, &t)?;
        if p.is_some() {
            return Err(read_only(rt));
        }
        let k = css_name(&rt.val_to_string(args.first().unwrap_or(&JsVal::Undefined)));
        let old = read(rt, n, None, &k);
        update(rt, n, &k, "", "");
        Ok(JsVal::str(old))
    });
}
