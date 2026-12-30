//! CSSOM Shorthand-to-Longhand Expansion and Canonical CSSOM §6.7.2 Serialization.

use crate::parser::Declaration;
use crate::validate::{
    canonical_flex_basis, canonical_gap_item, canonical_grid_line, canonical_inset_or_margin_item,
    canonical_length_or_pct, canonical_size_item, contains_var_or_env, is_css_wide_keyword,
    parse_flex_shorthand_parts, validate_property_value,
};
use crate::values::{split_top_level_char, split_top_level_spaces};

/// Maps legacy CSSOM property name aliases (CSS Snapshot / CSS Box Alignment / CSS Flexbox)
/// to their canonical standard property names.
pub fn canonical_property_alias(prop: &str) -> &str {
    match prop {
        "grid-gap" => "gap",
        "grid-row-gap" => "row-gap",
        "grid-column-gap" => "column-gap",
        "-webkit-flex" => "flex",
        "-webkit-flex-flow" => "flex-flow",
        "-webkit-flex-direction" => "flex-direction",
        "-webkit-flex-wrap" => "flex-wrap",
        "-webkit-flex-grow" => "flex-grow",
        "-webkit-flex-shrink" => "flex-shrink",
        "-webkit-flex-basis" => "flex-basis",
        "-webkit-order" => "order",
        "-webkit-align-items" => "align-items",
        "-webkit-align-self" => "align-self",
        "-webkit-align-content" => "align-content",
        "-webkit-justify-content" => "justify-content",
        "word-wrap" => "overflow-wrap",
        _ => prop,
    }
}

/// Returns the ordered constituent longhand property names for a CSSOM shorthand property.
pub fn shorthand_longhands(prop: &str) -> Option<&'static [&'static str]> {
    match canonical_property_alias(prop) {
        "flex" => Some(&["flex-grow", "flex-shrink", "flex-basis"]),
        "flex-flow" => Some(&["flex-direction", "flex-wrap"]),
        "grid-area" => Some(&[
            "grid-row-start",
            "grid-column-start",
            "grid-row-end",
            "grid-column-end",
        ]),
        "grid-row" => Some(&["grid-row-start", "grid-row-end"]),
        "grid-column" => Some(&["grid-column-start", "grid-column-end"]),
        "gap" => Some(&["row-gap", "column-gap"]),
        "text-wrap" => Some(&["text-wrap-mode", "text-wrap-style"]),
        "place-items" => Some(&["align-items", "justify-items"]),
        "place-self" => Some(&["align-self", "justify-self"]),
        "place-content" => Some(&["align-content", "justify-content"]),
        "inset" => Some(&["top", "right", "bottom", "left"]),
        "inset-block" => Some(&["inset-block-start", "inset-block-end"]),
        "inset-inline" => Some(&["inset-inline-start", "inset-inline-end"]),
        "margin" => Some(&["margin-top", "margin-right", "margin-bottom", "margin-left"]),
        "margin-block" => Some(&["margin-block-start", "margin-block-end"]),
        "margin-inline" => Some(&["margin-inline-start", "margin-inline-end"]),
        "padding" => Some(&[
            "padding-top",
            "padding-right",
            "padding-bottom",
            "padding-left",
        ]),
        "padding-block" => Some(&["padding-block-start", "padding-block-end"]),
        "padding-inline" => Some(&["padding-inline-start", "padding-inline-end"]),
        "overflow" => Some(&["overflow-x", "overflow-y"]),
        "max-size" => Some(&["max-width", "max-height"]),
        "scroll-padding" => Some(&[
            "scroll-padding-top",
            "scroll-padding-right",
            "scroll-padding-bottom",
            "scroll-padding-left",
        ]),
        "scroll-padding-block" => Some(&[
            "scroll-padding-block-start",
            "scroll-padding-block-end",
        ]),
        "scroll-padding-inline" => Some(&[
            "scroll-padding-inline-start",
            "scroll-padding-inline-end",
        ]),
        "scroll-margin" => Some(&[
            "scroll-margin-top",
            "scroll-margin-right",
            "scroll-margin-bottom",
            "scroll-margin-left",
        ]),
        "scroll-margin-block" => Some(&[
            "scroll-margin-block-start",
            "scroll-margin-block-end",
        ]),
        "scroll-margin-inline" => Some(&[
            "scroll-margin-inline-start",
            "scroll-margin-inline-end",
        ]),
        "overscroll-behavior" => Some(&["overscroll-behavior-x", "overscroll-behavior-y"]),
        _ => None,
    }
}

/// Ordered candidate shorthands for collapsing constituent longhands during `cssText` /
/// `style` attribute serialization (`grid-area` precedes `grid-row` / `grid-column`).
const SERIALIZABLE_SHORTHANDS: &[&str] = &[
    "flex",
    "flex-flow",
    "grid-area",
    "grid-row",
    "grid-column",
    "gap",
    "text-wrap",
    "place-items",
    "place-self",
    "place-content",
    "inset",
    "inset-block",
    "inset-inline",
    "margin",
    "margin-block",
    "margin-inline",
    "padding",
    "padding-block",
    "padding-inline",
    "overflow",
    "scroll-padding",
    "scroll-padding-block",
    "scroll-padding-inline",
    "scroll-margin",
    "scroll-margin-block",
    "scroll-margin-inline",
    "overscroll-behavior",
];

pub fn serialize_box_4(t: &str, r: &str, b: &str, l: &str) -> String {
    if l == r {
        if b == t {
            if r == t {
                t.to_owned()
            } else {
                format!("{t} {r}")
            }
        } else {
            format!("{t} {r} {b}")
        }
    } else {
        format!("{t} {r} {b} {l}")
    }
}

pub fn serialize_text_wrap(wrap: bool, balance: bool) -> &'static str {
    match (wrap, balance) {
        (true, false) => "wrap",
        (true, true) => "balance",
        (false, false) => "nowrap",
        (false, true) => "nowrap balance",
    }
}

/// Returns whether a canonicalized `<grid-line>` string is a single `<custom-ident>`
/// (not `auto`, not `span ...`, not an integer or `calc(...)` expression).
pub fn is_lone_grid_custom_ident(line: &str) -> bool {
    let toks = split_top_level_spaces(line);
    if toks.len() != 1 {
        return false;
    }
    let t = toks[0];
    if t.eq_ignore_ascii_case("auto") || t.eq_ignore_ascii_case("span") || t.contains('(') {
        return false;
    }
    t.parse::<i32>().is_err()
}

/// CSS Grid §8.4 omission rule: when `<grid-line>` end is omitted, it copies start if start is
/// a lone `<custom-ident>`, otherwise `auto`.
pub fn grid_line_default_end(start: &str) -> String {
    if is_lone_grid_custom_ident(start) {
        start.to_owned()
    } else {
        "auto".to_owned()
    }
}

pub fn serialize_grid_pair(start: &str, end: &str) -> String {
    if end == grid_line_default_end(start) {
        start.to_owned()
    } else {
        format!("{start} / {end}")
    }
}

pub fn serialize_grid_area(rs: &str, cs: &str, re: &str, ce: &str) -> String {
    if ce != grid_line_default_end(cs) {
        return format!("{rs} / {cs} / {re} / {ce}");
    }
    if re != grid_line_default_end(rs) {
        return format!("{rs} / {cs} / {re}");
    }
    if cs != grid_line_default_end(rs) {
        return format!("{rs} / {cs}");
    }
    rs.to_owned()
}

fn is_baseline_value(v: &str) -> bool {
    matches!(v, "baseline" | "first baseline" | "last baseline")
}

pub fn parse_place_shorthand(
    val: &str,
    align_prop: &str,
    justify_prop: &str,
    fallback_start_on_baseline: bool,
) -> Option<(String, String)> {
    let toks: Vec<&str> = val.split_ascii_whitespace().collect();
    if toks.is_empty() || toks.len() > 4 {
        return None;
    }
    if let Some(a) = validate_property_value(align_prop, val) {
        if let Some(j) = validate_property_value(justify_prop, val) {
            return Some((a, j));
        }
        if fallback_start_on_baseline && is_baseline_value(&a) {
            return Some((a, "start".to_owned()));
        }
    }
    for split in 1..toks.len() {
        let left = toks[..split].join(" ");
        let right = toks[split..].join(" ");
        if let (Some(a), Some(j)) = (
            validate_property_value(align_prop, &left),
            validate_property_value(justify_prop, &right),
        ) {
            return Some((a, j));
        }
    }
    None
}

pub fn serialize_place_content(align: &str, justify: &str) -> String {
    if align == justify || (is_baseline_value(align) && justify == "start") {
        align.to_owned()
    } else {
        format!("{align} {justify}")
    }
}

fn expand_box_2(
    val: &str,
    important: bool,
    names: [&str; 2],
    item_fn: impl Fn(&str) -> Option<String>,
) -> Option<Vec<Declaration>> {
    let toks = split_top_level_spaces(val);
    let (a, b) = match toks.as_slice() {
        [x] => {
            let cx = item_fn(x)?;
            (cx.clone(), cx)
        }
        [x, y] => (item_fn(x)?, item_fn(y)?),
        _ => return None,
    };
    Some(vec![
        Declaration {
            property: names[0].to_owned(),
            value: a,
            important,
        },
        Declaration {
            property: names[1].to_owned(),
            value: b,
            important,
        },
    ])
}

fn expand_box_4(
    val: &str,
    important: bool,
    names: [&str; 4],
    item_fn: impl Fn(&str) -> Option<String>,
) -> Option<Vec<Declaration>> {
    let toks = split_top_level_spaces(val);
    let (t, r, b, l) = match toks.as_slice() {
        [a] => {
            let ca = item_fn(a)?;
            (ca.clone(), ca.clone(), ca.clone(), ca)
        }
        [a, b] => {
            let ca = item_fn(a)?;
            let cb = item_fn(b)?;
            (ca.clone(), cb.clone(), ca, cb)
        }
        [a, b, c] => {
            let ca = item_fn(a)?;
            let cb = item_fn(b)?;
            let cc = item_fn(c)?;
            (ca, cb.clone(), cc, cb)
        }
        [a, b, c, d] => (item_fn(a)?, item_fn(b)?, item_fn(c)?, item_fn(d)?),
        _ => return None,
    };
    Some(vec![
        Declaration {
            property: names[0].to_owned(),
            value: t,
            important,
        },
        Declaration {
            property: names[1].to_owned(),
            value: r,
            important,
        },
        Declaration {
            property: names[2].to_owned(),
            value: b,
            important,
        },
        Declaration {
            property: names[3].to_owned(),
            value: l,
            important,
        },
    ])
}

/// Expands a validated `Declaration` into its constituent CSSOM longhands (or preserves it as
/// a single canonical declaration if it is already a longhand or contains `var()`/`env()`).
pub fn expand_declaration(decl: &Declaration) -> Vec<Declaration> {
    let prop = canonical_property_alias(&decl.property);
    let val = decl.value.trim();
    let imp = decl.important;

    if contains_var_or_env(val) {
        return vec![Declaration {
            property: prop.to_owned(),
            value: val.to_owned(),
            important: imp,
        }];
    }

    if let Some(longhands) = shorthand_longhands(prop) {
        if is_css_wide_keyword(val) {
            let kw = val.to_ascii_lowercase();
            return longhands
                .iter()
                .map(|&lh| Declaration {
                    property: lh.to_owned(),
                    value: kw.clone(),
                    important: imp,
                })
                .collect();
        }
    }

    let expanded = match prop {
        "flex" => parse_flex_shorthand_parts(val).map(|(g, s, b)| {
            vec![
                Declaration {
                    property: "flex-grow".to_owned(),
                    value: g,
                    important: imp,
                },
                Declaration {
                    property: "flex-shrink".to_owned(),
                    value: s,
                    important: imp,
                },
                Declaration {
                    property: "flex-basis".to_owned(),
                    value: b,
                    important: imp,
                },
            ]
        }),
        "flex-flow" => {
            let mut dir: Option<String> = None;
            let mut wrap: Option<String> = None;
            let mut ok = true;
            for t in val.split_ascii_whitespace() {
                let low = t.to_ascii_lowercase();
                if matches!(
                    low.as_str(),
                    "row" | "row-reverse" | "column" | "column-reverse"
                ) {
                    if dir.replace(low).is_some() {
                        ok = false;
                        break;
                    }
                } else if matches!(low.as_str(), "nowrap" | "wrap" | "wrap-reverse") {
                    if wrap.replace(low).is_some() {
                        ok = false;
                        break;
                    }
                } else {
                    ok = false;
                    break;
                }
            }
            (ok && (dir.is_some() || wrap.is_some())).then(|| {
                vec![
                    Declaration {
                        property: "flex-direction".to_owned(),
                        value: dir.unwrap_or_else(|| "row".to_owned()),
                        important: imp,
                    },
                    Declaration {
                        property: "flex-wrap".to_owned(),
                        value: wrap.unwrap_or_else(|| "nowrap".to_owned()),
                        important: imp,
                    },
                ]
            })
        }
        "grid-row" | "grid-column" => {
            let parts = split_top_level_char(val, b'/');
            if parts.is_empty() || parts.len() > 2 {
                None
            } else {
                let s_opt = canonical_grid_line(parts[0]);
                let e_opt = if parts.len() == 2 {
                    canonical_grid_line(parts[1])
                } else {
                    s_opt.as_deref().map(grid_line_default_end)
                };
                match (s_opt, e_opt) {
                    (Some(s), Some(e)) => {
                        let (p_start, p_end) = if prop == "grid-row" {
                            ("grid-row-start", "grid-row-end")
                        } else {
                            ("grid-column-start", "grid-column-end")
                        };
                        Some(vec![
                            Declaration {
                                property: p_start.to_owned(),
                                value: s,
                                important: imp,
                            },
                            Declaration {
                                property: p_end.to_owned(),
                                value: e,
                                important: imp,
                            },
                        ])
                    }
                    _ => None,
                }
            }
        }
        "grid-area" => {
            let parts = split_top_level_char(val, b'/');
            if parts.is_empty() || parts.len() > 4 {
                None
            } else {
                let mut canon = Vec::with_capacity(parts.len());
                let mut ok = true;
                for p in parts {
                    if let Some(c) = canonical_grid_line(p) {
                        canon.push(c);
                    } else {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    None
                } else {
                    let rs = canon[0].clone();
                    let cs = if canon.len() >= 2 {
                        canon[1].clone()
                    } else {
                        grid_line_default_end(&rs)
                    };
                    let re = if canon.len() >= 3 {
                        canon[2].clone()
                    } else {
                        grid_line_default_end(&rs)
                    };
                    let ce = if canon.len() >= 4 {
                        canon[3].clone()
                    } else {
                        grid_line_default_end(&cs)
                    };
                    Some(vec![
                        Declaration {
                            property: "grid-row-start".to_owned(),
                            value: rs,
                            important: imp,
                        },
                        Declaration {
                            property: "grid-column-start".to_owned(),
                            value: cs,
                            important: imp,
                        },
                        Declaration {
                            property: "grid-row-end".to_owned(),
                            value: re,
                            important: imp,
                        },
                        Declaration {
                            property: "grid-column-end".to_owned(),
                            value: ce,
                            important: imp,
                        },
                    ])
                }
            }
        }
        "gap" => expand_box_2(val, imp, ["row-gap", "column-gap"], canonical_gap_item),
        "text-wrap" => crate::validate::text_wrap(prop, val).map(|(wrap, balance)| {
            vec![
                Declaration {
                    property: "text-wrap-mode".to_owned(),
                    value: if wrap { "wrap" } else { "nowrap" }.to_owned(),
                    important: imp,
                },
                Declaration {
                    property: "text-wrap-style".to_owned(),
                    value: if balance { "balance" } else { "auto" }.to_owned(),
                    important: imp,
                },
            ]
        }),
        "place-items" => {
            parse_place_shorthand(val, "align-items", "justify-items", false).map(|(a, j)| {
                vec![
                    Declaration {
                        property: "align-items".to_owned(),
                        value: a,
                        important: imp,
                    },
                    Declaration {
                        property: "justify-items".to_owned(),
                        value: j,
                        important: imp,
                    },
                ]
            })
        }
        "place-self" => {
            parse_place_shorthand(val, "align-self", "justify-self", false).map(|(a, j)| {
                vec![
                    Declaration {
                        property: "align-self".to_owned(),
                        value: a,
                        important: imp,
                    },
                    Declaration {
                        property: "justify-self".to_owned(),
                        value: j,
                        important: imp,
                    },
                ]
            })
        }
        "place-content" => {
            parse_place_shorthand(val, "align-content", "justify-content", true).map(|(a, j)| {
                vec![
                    Declaration {
                        property: "align-content".to_owned(),
                        value: a,
                        important: imp,
                    },
                    Declaration {
                        property: "justify-content".to_owned(),
                        value: j,
                        important: imp,
                    },
                ]
            })
        }
        "inset" => expand_box_4(
            val,
            imp,
            ["top", "right", "bottom", "left"],
            canonical_inset_or_margin_item,
        ),
        "inset-block" => expand_box_2(
            val,
            imp,
            ["inset-block-start", "inset-block-end"],
            canonical_inset_or_margin_item,
        ),
        "inset-inline" => expand_box_2(
            val,
            imp,
            ["inset-inline-start", "inset-inline-end"],
            canonical_inset_or_margin_item,
        ),
        "margin" => expand_box_4(
            val,
            imp,
            ["margin-top", "margin-right", "margin-bottom", "margin-left"],
            canonical_inset_or_margin_item,
        ),
        "margin-block" => expand_box_2(
            val,
            imp,
            ["margin-block-start", "margin-block-end"],
            canonical_inset_or_margin_item,
        ),
        "margin-inline" => expand_box_2(
            val,
            imp,
            ["margin-inline-start", "margin-inline-end"],
            canonical_inset_or_margin_item,
        ),
        "padding" => expand_box_4(
            val,
            imp,
            [
                "padding-top",
                "padding-right",
                "padding-bottom",
                "padding-left",
            ],
            |t| canonical_length_or_pct(t, false),
        ),
        "padding-block" => expand_box_2(
            val,
            imp,
            ["padding-block-start", "padding-block-end"],
            |t| canonical_length_or_pct(t, false),
        ),
        "padding-inline" => expand_box_2(
            val,
            imp,
            ["padding-inline-start", "padding-inline-end"],
            |t| canonical_length_or_pct(t, false),
        ),
        "overflow" => expand_box_2(val, imp, ["overflow-x", "overflow-y"], |t| {
            let low = t.to_ascii_lowercase();
            matches!(
                low.as_str(),
                "visible" | "hidden" | "clip" | "scroll" | "auto" | "overlay"
            )
            .then_some(low)
        }),
        "max-size" => expand_box_2(val, imp, ["max-width", "max-height"], |t| {
            canonical_size_item(t, true)
        }),
        "scroll-padding" => expand_box_4(
            val,
            imp,
            [
                "scroll-padding-top",
                "scroll-padding-right",
                "scroll-padding-bottom",
                "scroll-padding-left",
            ],
            crate::validate::canonical_scroll_padding_item,
        ),
        "scroll-padding-block" => expand_box_2(
            val,
            imp,
            ["scroll-padding-block-start", "scroll-padding-block-end"],
            crate::validate::canonical_scroll_padding_item,
        ),
        "scroll-padding-inline" => expand_box_2(
            val,
            imp,
            ["scroll-padding-inline-start", "scroll-padding-inline-end"],
            crate::validate::canonical_scroll_padding_item,
        ),
        "scroll-margin" => expand_box_4(
            val,
            imp,
            [
                "scroll-margin-top",
                "scroll-margin-right",
                "scroll-margin-bottom",
                "scroll-margin-left",
            ],
            crate::validate::canonical_scroll_margin_item,
        ),
        "scroll-margin-block" => expand_box_2(
            val,
            imp,
            ["scroll-margin-block-start", "scroll-margin-block-end"],
            crate::validate::canonical_scroll_margin_item,
        ),
        "scroll-margin-inline" => expand_box_2(
            val,
            imp,
            ["scroll-margin-inline-start", "scroll-margin-inline-end"],
            crate::validate::canonical_scroll_margin_item,
        ),
        "overscroll-behavior" => {
            let tokens = split_top_level_spaces(val);
            let mut parts = Vec::with_capacity(tokens.len());
            let mut valid = (1..=2).contains(&tokens.len());
            if valid {
                for t in tokens {
                    match crate::validate::canonical_overscroll_behavior_item(t) {
                        Some(v) => parts.push(v),
                        None => {
                            valid = false;
                            break;
                        }
                    }
                }
            }
            if valid {
                let (x, y) = if parts.len() == 1 {
                    (parts[0].clone(), parts[0].clone())
                } else {
                    (parts[0].clone(), parts[1].clone())
                };
                Some(vec![
                    Declaration {
                        property: "overscroll-behavior-x".to_owned(),
                        value: x,
                        important: imp,
                    },
                    Declaration {
                        property: "overscroll-behavior-y".to_owned(),
                        value: y,
                        important: imp,
                    },
                ])
            } else {
                None
            }
        }
        _ => None,
    };

    expanded.unwrap_or_else(|| {
        let _ = canonical_flex_basis;
        vec![Declaration {
            property: prop.to_owned(),
            value: val.to_owned(),
            important: imp,
        }]
    })
}

/// Properties that `all` never resets (CSS Cascade 4 §3.1): `direction`, `unicode-bidi`
/// and custom properties.
pub fn excluded_from_all(prop: &str) -> bool {
    prop.starts_with("--") || matches!(prop, "direction" | "unicode-bidi")
}

/// A shorthand entry that stays unexpanded in a declaration list holds a pending-substitution
/// value (CSS Variables 1 §3.2): its longhands are resolved only at computed-value time.
fn pending_longhands(d: &Declaration) -> Option<&'static [&'static str]> {
    shorthand_longhands(&d.property)
}

/// Where the specified value of a longhand comes from inside a declaration list.
#[derive(Clone, Copy)]
enum Slot<'a> {
    Explicit(&'a Declaration),
    /// Owned by the pending-substitution shorthand at this index.
    Pending(usize),
    /// Reset by an `all` declaration.
    All(&'a Declaration),
    Absent,
}

/// A non-custom declaration with an empty value acts as an internal CSSOM tombstone masking a
/// single longhand that was removed from an active pending-substitution `var()` shorthand.
fn is_tombstone(d: &Declaration) -> bool {
    !d.property.starts_with("--") && d.value.is_empty()
}

fn longhand_slot<'a>(list: &'a [Declaration], prop: &str) -> Slot<'a> {
    if let Some(d) = list.iter().find(|d| d.property == prop) {
        return if is_tombstone(d) {
            Slot::Absent
        } else {
            Slot::Explicit(d)
        };
    }
    if let Some(i) = list
        .iter()
        .rposition(|d| pending_longhands(d).is_some_and(|lh| lh.contains(&prop)))
    {
        return Slot::Pending(i);
    }
    if !excluded_from_all(prop)
        && let Some(d) = list.iter().find(|d| d.property == "all")
    {
        return Slot::All(d);
    }
    Slot::Absent
}

/// Longhands still owned by the pending-substitution shorthand at `idx` (not overridden by an
/// explicit longhand or by a later pending shorthand).
fn owned_longhands(list: &[Declaration], idx: usize) -> Vec<&'static str> {
    let Some(longhands) = pending_longhands(&list[idx]) else {
        return Vec::new();
    };
    longhands
        .iter()
        .copied()
        .filter(|lh| matches!(longhand_slot(list, lh), Slot::Pending(i) if i == idx))
        .collect()
}

fn is_intact_pending(list: &[Declaration], idx: usize) -> bool {
    pending_longhands(&list[idx])
        .is_some_and(|lh| owned_longhands(list, idx).len() == lh.len())
}

/// Applies one expanded declaration. `block` selects declaration-block parsing semantics
/// (`style=""`, `cssText = ...`), where a later normal declaration never overrides an earlier
/// `!important` one; otherwise CSSOM `setProperty` semantics replace the value unconditionally.
fn apply_item(list: &mut Vec<Declaration>, item: Declaration, block: bool) {
    let blocked_by = |d: &Declaration| block && d.important && !item.important;

    if item.property == "all" {
        if list.iter().any(|d| d.property == "all" && blocked_by(d)) {
            return;
        }
        list.retain(|d| excluded_from_all(&d.property) || blocked_by(d));
        list.push(item);
        return;
    }

    let resets_with_all = !excluded_from_all(&item.property);
    if resets_with_all && list.iter().any(|d| d.property == "all" && blocked_by(d)) {
        return;
    }

    if let Some(longhands) = shorthand_longhands(&item.property) {
        // A pending-substitution shorthand replaces its own longhands and any pending shorthand
        // that it fully covers; partially overlapping shorthands keep their other longhands.
        // In declaration-block parsing (`block == true`), an earlier `!important` declaration
        // retains ownership of every longhand it covers against a later normal declaration.
        let lh_blocked = |lh: &str| {
            list.iter().any(|d| {
                blocked_by(d)
                    && (d.property == lh
                        || (!excluded_from_all(lh) && d.property == "all")
                        || pending_longhands(d).is_some_and(|other| other.contains(&lh)))
            })
        };
        if block && !item.important && longhands.iter().all(|lh| lh_blocked(lh)) {
            return;
        }
        list.retain(|d| {
            if d.property == item.property {
                return blocked_by(d);
            }
            if longhands.contains(&d.property.as_str()) {
                return blocked_by(d);
            }
            if let Some(other) = pending_longhands(d)
                && other.iter().all(|lh| longhands.contains(lh))
            {
                return blocked_by(d);
            }
            true
        });
        if block && !item.important {
            let pos = list
                .iter()
                .position(|d| d.important && pending_longhands(d).is_some())
                .unwrap_or(list.len());
            list.insert(pos, item);
        } else {
            list.push(item);
        }
        prune_dead_pending(list);
        return;
    }

    let prop = item.property.clone();
    if list.iter().any(|d| d.property == prop && blocked_by(d)) {
        return;
    }
    if let Some(si) = list
        .iter()
        .rposition(|d| pending_longhands(d).is_some_and(|lh| lh.contains(&prop.as_str())))
        && blocked_by(&list[si])
    {
        return;
    }

    // The declaration must follow every entry it overrides in the attribute's cascade order:
    // an `all` reset, any pending shorthand that covers it, and any earlier property in the
    // same physical/logical resolution group (CSSOM §6.7.3).
    let item_group = mapping_group(&prop);
    let must_follow = list
        .iter()
        .enumerate()
        .filter(|(_, d)| {
            (resets_with_all && d.property == "all")
                || pending_longhands(d).is_some_and(|lh| lh.contains(&prop.as_str()))
                || (d.property != prop
                    && item_group.is_some()
                    && mapping_group(&d.property) == item_group)
        })
        .map(|(i, _)| i)
        .max();
    match list.iter().position(|d| d.property == prop) {
        Some(i) if must_follow.is_none_or(|m| i > m) => list[i] = item,
        Some(i) => {
            list.remove(i);
            list.push(item);
        }
        None => list.push(item),
    }

    prune_dead_pending(list);
}

fn prune_dead_pending(list: &mut Vec<Declaration>) {
    // Pending shorthands whose longhands are all explicitly overridden or removed no longer contribute.
    let dead: Vec<usize> = list
        .iter()
        .enumerate()
        .filter(|(i, d)| pending_longhands(d).is_some() && owned_longhands(list, *i).is_empty())
        .map(|(i, _)| i)
        .collect();
    for i in dead.into_iter().rev() {
        list.remove(i);
    }
    // Drop tombstones that no longer mask any active pending shorthand.
    let covered_by_pending: Vec<bool> = list
        .iter()
        .map(|d| {
            !is_tombstone(d)
                || list
                    .iter()
                    .any(|p| pending_longhands(p).is_some_and(|lh| lh.contains(&d.property.as_str())))
        })
        .collect();
    let mut keep = covered_by_pending.into_iter();
    list.retain(|_| keep.next().unwrap_or(true));
}

/// Applies a declaration with CSSOM `setProperty` semantics (CSSOM §6.7.3), expanding
/// shorthands into longhands and keeping pending-substitution shorthands unexpanded.
pub fn apply_declaration_to_list(list: &mut Vec<Declaration>, decl: &Declaration) {
    for item in expand_declaration(decl) {
        apply_item(list, item, false);
    }
}

/// Parses a declaration block (`style` attribute, `cssText` setter) into a normalized CSSOM
/// list. Later declarations override earlier ones unless the earlier one is `!important`
/// and the later one is not.
pub fn expand_declaration_list(raw: Vec<Declaration>) -> Vec<Declaration> {
    let mut out = Vec::with_capacity(raw.len());
    for d in raw {
        for item in expand_declaration(&d) {
            apply_item(&mut out, item, true);
        }
    }
    out
}

/// Longhand property names exposed by `CSSStyleDeclaration.length` / `item()` in order;
/// a pending-substitution shorthand contributes the longhands it still owns.
pub fn declared_property_names(list: &[Declaration]) -> Vec<String> {
    let mut out = Vec::with_capacity(list.len());
    for (i, d) in list.iter().enumerate() {
        if is_tombstone(d) {
            continue;
        }
        if pending_longhands(d).is_some() {
            out.extend(owned_longhands(list, i).into_iter().map(str::to_owned));
        } else {
            out.push(d.property.clone());
        }
    }
    out
}

/// Reads the specified value and priority of `prop` (`getPropertyValue` /
/// `getPropertyPriority`). A longhand owned by a pending-substitution shorthand reads as the
/// empty string with the shorthand's priority. `known_property` allows longhands reset by `all`
/// to report the `all` keyword.
pub fn property_value(list: &[Declaration], prop: &str, known_property: bool) -> (String, bool) {
    let canon = canonical_property_alias(prop);
    if canon == "all" {
        return list
            .iter()
            .find(|d| d.property == "all")
            .filter(|_| {
                list.iter()
                    .all(|o| o.property == "all" || excluded_from_all(&o.property))
            })
            .map(|d| (d.value.clone(), d.important))
            .unwrap_or_default();
    }
    if shorthand_longhands(canon).is_some() {
        return serialize_shorthand(canon, list).unwrap_or_default();
    }
    match longhand_slot(list, canon) {
        Slot::Explicit(d) => (d.value.clone(), d.important),
        Slot::Pending(i) => (String::new(), list[i].important),
        Slot::All(d) if known_property => (d.value.clone(), d.important),
        _ => Default::default(),
    }
}

/// Removes `prop` (and all constituent longhands if `prop` is a shorthand, or the `all`
/// declaration itself when `prop == "all"`) from `list`, preserving any remaining longhands of
/// partially overlapping pending-substitution `var()` shorthands.
pub fn remove_property_from_list(list: &mut Vec<Declaration>, prop: &str) -> String {
    let canon = canonical_property_alias(prop);
    let old = property_value(list, canon, true).0;
    if canon == "all" {
        list.retain(|d| d.property != "all");
        prune_dead_pending(list);
        return old;
    }
    if let Some(longhands) = shorthand_longhands(canon) {
        list.retain(|d| {
            if d.property == canon || longhands.contains(&d.property.as_str()) {
                return false;
            }
            !pending_longhands(d).is_some_and(|other| other.iter().all(|lh| longhands.contains(lh)))
        });
        for &lh in longhands {
            let needs_mask = list
                .iter()
                .any(|d| pending_longhands(d).is_some_and(|other| other.contains(&lh)));
            if needs_mask {
                list.push(Declaration {
                    property: lh.to_owned(),
                    value: String::new(),
                    important: false,
                });
            }
        }
        prune_dead_pending(list);
        return old;
    }
    list.retain(|d| d.property != canon);
    let needs_mask = list
        .iter()
        .any(|d| pending_longhands(d).is_some_and(|lh| lh.contains(&canon)));
    if needs_mask {
        list.push(Declaration {
            property: canon.to_owned(),
            value: String::new(),
            important: false,
        });
    }
    prune_dead_pending(list);
    old
}

/// Serializes a shorthand property from a CSSOM declaration list per CSSOM §6.7.2.
/// Returns `Some((value, important))` iff all constituent longhands have values with matching
/// `!important` flags, or all of them are still owned by this shorthand's pending substitution.
pub fn serialize_shorthand(prop: &str, decls: &[Declaration]) -> Option<(String, bool)> {
    let canon = canonical_property_alias(prop);
    let longhands = shorthand_longhands(canon)?;
    let slots: Vec<Slot<'_>> = longhands.iter().map(|lh| longhand_slot(decls, lh)).collect();
    if let Some(Slot::Pending(owner)) = slots.first().copied() {
        if slots.iter().all(|s| matches!(s, Slot::Pending(i) if *i == owner)) {
            let d = &decls[owner];
            // Only the shorthand that declared the pending value serializes it.
            return (canonical_property_alias(&d.property) == canon)
                .then(|| (d.value.clone(), d.important));
        }
        return None;
    }
    let mut vals: Vec<&str> = Vec::with_capacity(longhands.len());
    let mut expected_imp: Option<bool> = None;
    for slot in &slots {
        let d = match slot {
            Slot::Explicit(d) | Slot::All(d) => *d,
            Slot::Pending(_) | Slot::Absent => return None,
        };
        if expected_imp.is_some_and(|imp| imp != d.important) {
            return None;
        }
        expected_imp = Some(d.important);
        vals.push(d.value.as_str());
    }
    let imp = expected_imp.unwrap_or(false);

    // CSS-wide keywords & `var()`/`env()` on longhands:
    if vals.iter().any(|v| contains_var_or_env(v)) {
        return None;
    }
    if vals.iter().any(|v| is_css_wide_keyword(v)) {
        let first_low = vals[0].to_ascii_lowercase();
        if is_css_wide_keyword(&first_low)
            && vals[1..].iter().all(|v| v.eq_ignore_ascii_case(&first_low))
        {
            return Some((first_low, imp));
        }
        return None;
    }

    let serialized = match canon {
        "text-wrap" => serialize_text_wrap(vals[0] == "wrap", vals[1] == "balance").to_owned(),
        "flex" => format!("{} {} {}", vals[0], vals[1], vals[2]),
        "flex-flow" => match (vals[0], vals[1]) {
            (d, "nowrap") => d.to_owned(),
            ("row", w) => w.to_owned(),
            (d, w) => format!("{d} {w}"),
        },
        "grid-area" => serialize_grid_area(vals[0], vals[1], vals[2], vals[3]),
        "grid-row" | "grid-column" => serialize_grid_pair(vals[0], vals[1]),
        "inset" | "margin" | "padding" => serialize_box_4(vals[0], vals[1], vals[2], vals[3]),
        "inset-block"
        | "inset-inline"
        | "margin-block"
        | "margin-inline"
        | "padding-block"
        | "padding-inline"
        | "gap"
        | "overflow"
        | "max-size"
        | "scroll-padding-block"
        | "scroll-padding-inline"
        | "scroll-margin-block"
        | "scroll-margin-inline"
        | "overscroll-behavior"
        | "place-items"
        | "place-self" => {
            if vals[0] == vals[1] {
                vals[0].to_owned()
            } else {
                format!("{} {}", vals[0], vals[1])
            }
        }
        "scroll-padding" | "scroll-margin" => {
            serialize_box_4(vals[0], vals[1], vals[2], vals[3])
        }
        "place-content" => serialize_place_content(vals[0], vals[1]),
        _ => return None,
    };
    Some((serialized, imp))
}

fn mapping_group(prop: &str) -> Option<u8> {
    match prop {
        "margin-top"
        | "margin-right"
        | "margin-bottom"
        | "margin-left"
        | "margin-block-start"
        | "margin-block-end"
        | "margin-inline-start"
        | "margin-inline-end" => Some(1),
        "padding-top"
        | "padding-right"
        | "padding-bottom"
        | "padding-left"
        | "padding-block-start"
        | "padding-block-end"
        | "padding-inline-start"
        | "padding-inline-end" => Some(2),
        "top"
        | "right"
        | "bottom"
        | "left"
        | "inset-block-start"
        | "inset-block-end"
        | "inset-inline-start"
        | "inset-inline-end" => Some(3),
        "max-width" | "max-height" | "max-inline-size" | "max-block-size" => Some(4),
        "min-width" | "min-height" | "min-inline-size" | "min-block-size" => Some(5),
        "width" | "height" | "inline-size" | "block-size" => Some(6),
        // Both properties set the wrapping mode. A setter must not leave a
        // later white-space declaration in a position to undo the change.
        "white-space" | "text-wrap-mode" => Some(8),
        p if p.starts_with("border-top")
            || p.starts_with("border-right")
            || p.starts_with("border-bottom")
            || p.starts_with("border-left")
            || p.starts_with("border-block")
            || p.starts_with("border-inline") =>
        {
            Some(7)
        }
        _ => None,
    }
}

fn serialize_list(decls: &[Declaration], keep_partial_pending: bool) -> String {
    let mut consumed = vec![false; decls.len()];
    let mut out = Vec::with_capacity(decls.len());
    let prio = |imp: bool| if imp { " !important" } else { "" };

    for i in 0..decls.len() {
        if consumed[i] {
            continue;
        }
        let d = &decls[i];
        if is_tombstone(d) {
            consumed[i] = true;
            continue;
        }
        if pending_longhands(d).is_some() {
            consumed[i] = true;
            // CSSOM omits longhands whose pending substitution was partially overridden; the
            // `style` attribute keeps the shorthand so the remaining longhands still cascade.
            if keep_partial_pending || is_intact_pending(decls, i) {
                out.push(format!("{}: {}{};", d.property, d.value, prio(d.important)));
            }
            continue;
        }
        let mut collapsed = false;
        for &sh in SERIALIZABLE_SHORTHANDS {
            let Some(longhands) = shorthand_longhands(sh) else {
                continue;
            };
            if !longhands.contains(&d.property.as_str()) {
                continue;
            }
            let mut indices = Vec::with_capacity(longhands.len());
            for &lh in longhands {
                if let Some(pos) = decls
                    .iter()
                    .enumerate()
                    .position(|(idx, item)| !consumed[idx] && item.property == lh)
                {
                    indices.push(pos);
                }
            }
            if indices.len() != longhands.len() {
                continue;
            }
            let lo = *indices.iter().min().unwrap_or(&i);
            let hi = *indices.iter().max().unwrap_or(&i);
            let sh_group = mapping_group(longhands[0]);
            // Collapsing must not move a longhand across an `all` reset, a pending shorthand,
            // a removal tombstone, or an intervening logical/physical property from the same group.
            if decls[lo..=hi].iter().enumerate().any(|(off, x)| {
                !indices.contains(&(lo + off))
                    && (x.property == "all"
                        || is_tombstone(x)
                        || pending_longhands(x).is_some()
                        || (sh_group.is_some() && mapping_group(&x.property) == sh_group))
            }) {
                continue;
            }
            let group: Vec<Declaration> = indices.iter().map(|&k| decls[k].clone()).collect();
            if let Some((val, imp)) = serialize_shorthand(sh, &group) {
                for idx in indices {
                    consumed[idx] = true;
                }
                out.push(format!("{sh}: {val}{};", prio(imp)));
                collapsed = true;
                break;
            }
        }
        if !collapsed {
            consumed[i] = true;
            out.push(format!("{}: {}{};", d.property, d.value, prio(d.important)));
        }
    }

    out.join(" ")
}

/// Serializes a CSSOM declaration list into canonical `cssText` per CSSOM §6.7.2, collapsing
/// complete matching longhand groups back into their shortest shorthand form.
pub fn serialize_cssom_declarations(decls: &[Declaration]) -> String {
    serialize_list(decls, false)
}

/// Serializes a CSSOM declaration list into `style` attribute text that reproduces the same
/// list (and cascade) when parsed again, including partially overridden pending shorthands.
pub fn serialize_declarations_for_attribute(decls: &[Declaration]) -> String {
    serialize_list(decls, true)
}

/// Returns `true` when `decls` carries CSSOM-only state (a partial pending `var()` shorthand
/// override or a per-longhand removal tombstone) that cannot be round-tripped losslessly through
/// canonical `cssText` alone.
pub fn needs_cssom_override(decls: &[Declaration]) -> bool {
    decls.iter().enumerate().any(|(i, d)| {
        is_tombstone(d) || (pending_longhands(d).is_some() && !is_intact_pending(decls, i))
    })
}

/// Converts an element's stored `cssom_style` tuples into inline cascade declarations plus an
/// optional owned-longhand allowlist for each entry (restricting partially-owned pending `var()`
/// shorthands to only their remaining unremoved/unoverridden longhands).
pub fn inline_cascade_declarations(
    items: &[(String, String, bool)],
) -> (Vec<Declaration>, Vec<Option<Vec<&'static str>>>) {
    let list: Vec<Declaration> = items
        .iter()
        .map(|(p, v, imp)| Declaration {
            property: p.clone(),
            value: v.clone(),
            important: *imp,
        })
        .collect();
    let mut out_decls = Vec::with_capacity(list.len());
    let mut out_subsets = Vec::with_capacity(list.len());
    for (i, d) in list.iter().enumerate() {
        if is_tombstone(d) {
            continue;
        }
        if pending_longhands(d).is_some() && !is_intact_pending(&list, i) {
            let owned = owned_longhands(&list, i);
            if !owned.is_empty() {
                out_decls.push(d.clone());
                out_subsets.push(Some(owned));
            }
        } else {
            out_decls.push(d.clone());
            out_subsets.push(None);
        }
    }
    (out_decls, out_subsets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{Declaration, parse_declarations, parse_stylesheet, validate_and_canonicalize_inserted_rule};
    use crate::validate::validate_property_value;
    use crate::{InteractionState, MediaViewport, UnicodeBidi, compute_styles};

    fn decl(property: &str, value: &str, important: bool) -> Declaration {
        Declaration {
            property: property.to_owned(),
            value: value.to_owned(),
            important,
        }
    }

    #[test]
    fn flex_and_flex_flow_expand_and_collapse_canonically() {
        let cases = [
            ("1", ("1", "1", "0%"), "1 1 0%"),
            ("auto", ("1", "1", "auto"), "1 1 auto"),
            ("none", ("0", "0", "auto"), "0 0 auto"),
            ("0", ("0", "1", "0%"), "0 1 0%"),
            ("10px", ("1", "1", "10px"), "1 1 10px"),
            ("content", ("1", "1", "content"), "1 1 content"),
            ("2 3 fit-content(20%)", ("2", "3", "fit-content(20%)"), "2 3 fit-content(20%)"),
        ];
        for (input, (g, s, b), expected_sh) in cases {
            let mut list = Vec::new();
            let parsed = parse_declarations(&format!("flex: {input}"));
            assert_eq!(parsed.len(), 1, "input={input}");
            apply_declaration_to_list(&mut list, &parsed[0]);
            assert_eq!(list.len(), 3);
            assert_eq!(list[0].property, "flex-grow");
            assert_eq!(list[0].value, g);
            assert_eq!(list[1].property, "flex-shrink");
            assert_eq!(list[1].value, s);
            assert_eq!(list[2].property, "flex-basis");
            assert_eq!(list[2].value, b);
            assert_eq!(
                serialize_shorthand("flex", &list),
                Some((expected_sh.to_owned(), false))
            );
            assert_eq!(
                serialize_cssom_declarations(&list),
                format!("flex: {expected_sh};")
            );
        }

        let mut flow = Vec::new();
        apply_declaration_to_list(&mut flow, &decl("flex-flow", "column wrap-reverse", true));
        assert_eq!(flow.len(), 2);
        assert_eq!(
            serialize_cssom_declarations(&flow),
            "flex-flow: column wrap-reverse !important;"
        );
    }

    #[test]
    fn grid_area_row_column_omission_and_escape_canonicalization() {
        let mut list = Vec::new();
        let parsed = parse_declarations(r"grid-area: \31st / b / \31st / b");
        assert_eq!(parsed.len(), 1);
        apply_declaration_to_list(&mut list, &parsed[0]);
        assert_eq!(list.len(), 4);
        assert_eq!(list[0].value, r"\31 st");
        assert_eq!(
            serialize_shorthand("grid-area", &list),
            Some((r"\31 st / b".to_owned(), false))
        );
        assert_eq!(
            serialize_shorthand("grid-row", &list),
            Some((r"\31 st".to_owned(), false))
        );

        // `<integer>` / `span` lines cannot be omitted when identical because only `<custom-ident>` copies to `-end`.
        let mut num_list = Vec::new();
        apply_declaration_to_list(&mut num_list, &decl("grid-area", "2 / 3 / 2 / 3", false));
        assert_eq!(
            serialize_shorthand("grid-area", &num_list),
            Some(("2 / 3 / 2 / 3".to_owned(), false))
        );

        assert!(validate_property_value("grid-column-start", "first span 1").is_none());
        assert!(validate_property_value("grid-row-end", "2 span last").is_none());
        assert_eq!(
            validate_property_value("grid-column-start", "span 1 foo").as_deref(),
            Some("span foo")
        );
        assert_eq!(
            validate_property_value("grid-row-start", "calc(sibling-index() - 2)").as_deref(),
            Some("calc(-2 + sibling-index())")
        );
    }

    #[test]
    fn box_gap_place_overflow_shorthands_priority_and_var_pending() {
        let mut list = Vec::new();
        apply_declaration_to_list(&mut list, &decl("inset", "10px 20px", false));
        assert_eq!(list.len(), 4);
        assert_eq!(serialize_cssom_declarations(&list), "inset: 10px 20px;");

        // Mismatched `!important` flags prevent shorthand serialization.
        apply_declaration_to_list(&mut list, &decl("top", "10px", true));
        assert_eq!(serialize_shorthand("inset", &list), None);

        // `var(...)` on a shorthand stays as the shorthand entry (`s.gap == "var(--g)"`, longhands pending),
        // while `var(...)` on constituent longhands cannot collapse back into the shorthand.
        let mut vlist = Vec::new();
        apply_declaration_to_list(&mut vlist, &decl("gap", "var(--g)", false));
        assert_eq!(vlist.len(), 1);
        assert_eq!(
            serialize_shorthand("gap", &vlist),
            Some(("var(--g)".to_owned(), false))
        );
        let mut lh_vars = Vec::new();
        apply_declaration_to_list(&mut lh_vars, &decl("row-gap", "var(--g)", false));
        apply_declaration_to_list(&mut lh_vars, &decl("column-gap", "var(--g)", false));
        assert_eq!(lh_vars.len(), 2);
        assert_eq!(serialize_shorthand("gap", &lh_vars), None);

        let mut ov = Vec::new();
        apply_declaration_to_list(&mut ov, &decl("overflow", "hidden clip", false));
        assert_eq!(serialize_cssom_declarations(&ov), "overflow: hidden clip;");
        let removed = remove_property_from_list(&mut ov, "overflow");
        assert_eq!(removed, "hidden clip");
        assert!(ov.is_empty());
    }

    #[test]
    fn sizing_positioning_and_all_grammar_validation() {
        assert_eq!(validate_property_value("top", "0").as_deref(), Some("0px"));
        assert!(validate_property_value("top", "0deg").is_none());
        assert!(validate_property_value("inset", "none").is_none());

        assert_eq!(
            validate_property_value("width", "fit-content(10px)").as_deref(),
            Some("fit-content(10px)")
        );
        assert!(validate_property_value("width", "-5px").is_none());
        assert!(validate_property_value("width", "none").is_none());
        assert!(validate_property_value("min-height", "-1%").is_none());

        assert_eq!(validate_property_value("max-width", "none").as_deref(), Some("none"));
        assert_eq!(
            validate_property_value("max-height", "min-content").as_deref(),
            Some("min-content")
        );
        assert!(validate_property_value("max-width", "auto").is_none());
        assert!(validate_property_value("max-block-size", "-10px").is_none());

        for kw in ["initial", "inherit", "unset", "revert", "revert-layer"] {
            assert_eq!(validate_property_value("all", kw).as_deref(), Some(kw));
        }
        assert!(validate_property_value("all", "none").is_none());
        assert!(validate_property_value("all", "auto").is_none());
        assert!(validate_property_value("all", "0").is_none());
    }

    #[test]
    fn conditional_import_layer_validation_and_all_bidi_exclusion() {
        let vp = MediaViewport {
            width: 800.0,
            height: 600.0,
            dark_mode: false,
            reduced_motion: false,
        };
        let sheet = parse_stylesheet(
            r#"
            @import url("a.css") layer(base.theme) supports(display: grid) (min-width: 400px);
            @import "b.css" supports(display: bogusthing);
            "#,
        );
        assert_eq!(sheet.import_rules.len(), 2);
        assert_eq!(sheet.import_rules[0].layer.as_deref(), Some("base.theme"));
        assert_eq!(sheet.import_rules[0].supports.as_deref(), Some("display: grid"));
        assert!(sheet.import_rules[0].is_active(vp));
        assert!(!sheet.import_rules[1].is_active(vp));

        assert!(validate_and_canonicalize_inserted_rule("@layer;").is_none());
        assert!(validate_and_canonicalize_inserted_rule("@layer a, b {}").is_none());
        assert!(validate_and_canonicalize_inserted_rule("@layer initial;").is_none());
        assert!(validate_and_canonicalize_inserted_rule("@layer a.b, c;").is_some());

        let doc = ferrum_html::parse_html(
            "<!doctype html><bdo id='x' dir='rtl'>abc</bdo>",
        );
        let s = parse_stylesheet("#x { --k: 42; color: red; all: initial; }");
        let styles = compute_styles(&doc, &[s], vp, &InteractionState::default());
        let x = doc.get_element_by_id("x").unwrap();
        assert!(styles[&x].direction_rtl);
        assert_eq!(styles[&x].unicode_bidi, UnicodeBidi::BidiOverride);
        assert_eq!(styles[&x].custom_props.get("--k"), Some("42"));
    }
}
