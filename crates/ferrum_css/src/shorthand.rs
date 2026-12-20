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
    "max-size",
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

/// Applies an expanded declaration sequence onto an existing CSSOM declaration list,
/// preserving CSSOM §6.7.3 order and cleaning up overlapping pending-substitution (`var()`)
/// shorthands or constituent longhands.
pub fn apply_declaration_to_list(list: &mut Vec<Declaration>, decl: &Declaration) {
    let expanded = expand_declaration(decl);
    for item in expanded {
        if let Some(longhands) = shorthand_longhands(&item.property) {
            // `item` is an unexpanded `var()` shorthand: remove its constituent longhands
            // and any sub-shorthand whose longhands overlap with `longhands`.
            list.retain(|existing| {
                if longhands.contains(&existing.property.as_str()) {
                    return false;
                }
                if let Some(other_lh) = shorthand_longhands(&existing.property)
                    && existing.property != item.property
                    && other_lh.iter().any(|lh| longhands.contains(lh))
                {
                    return false;
                }
                true
            });
        } else {
            // `item` is a longhand: drop any pending-substitution `var()` shorthand that
            // covers this longhand.
            list.retain(|existing| {
                if let Some(sh_lh) = shorthand_longhands(&existing.property) {
                    !sh_lh.contains(&item.property.as_str())
                } else {
                    true
                }
            });
        }
        if let Some(slot) = list.iter_mut().find(|d| d.property == item.property) {
            slot.value = item.value;
            slot.important = item.important;
        } else {
            list.push(item);
        }
    }
}

/// Expands a raw list of parsed declarations into a normalized CSSOM longhand list.
pub fn expand_declaration_list(raw: Vec<Declaration>) -> Vec<Declaration> {
    let mut out = Vec::with_capacity(raw.len());
    for d in raw {
        apply_declaration_to_list(&mut out, &d);
    }
    out
}

/// Removes `prop` (and all constituent longhands / overlapping sub-shorthands if `prop` is a
/// shorthand) from `list`, returning the previous serialized value (or `""` if absent).
pub fn remove_property_from_list(list: &mut Vec<Declaration>, prop: &str) -> String {
    let canon = canonical_property_alias(prop);
    if shorthand_longhands(canon).is_some() {
        let old = serialize_shorthand(canon, list)
            .map(|(v, _)| v)
            .unwrap_or_default();
        let longhands = shorthand_longhands(canon).unwrap();
        list.retain(|d| {
            if d.property == canon || longhands.contains(&d.property.as_str()) {
                return false;
            }
            if let Some(other_lh) = shorthand_longhands(&d.property)
                && other_lh.iter().any(|lh| longhands.contains(lh))
            {
                return false;
            }
            true
        });
        old
    } else {
        // If covered by a pending-substitution `var()` shorthand, removing a single longhand
        // cannot split `var()`, so clear that pending shorthand.
        let mut old = String::new();
        if let Some(idx) = list.iter().position(|d| d.property == canon) {
            old = list.remove(idx).value;
        } else {
            list.retain(|d| {
                if let Some(sh_lh) = shorthand_longhands(&d.property) {
                    !sh_lh.contains(&canon)
                } else {
                    true
                }
            });
        }
        old
    }
}

/// Serializes a shorthand property from a CSSOM declaration list per CSSOM §6.7.2.
/// Returns `Some((value, important))` iff all constituent longhands are present with matching
/// `!important` flags (or a pending-substitution `var()` entry exists for the shorthand itself).
pub fn serialize_shorthand(prop: &str, decls: &[Declaration]) -> Option<(String, bool)> {
    let canon = canonical_property_alias(prop);
    if let Some(direct) = decls.iter().find(|d| d.property == canon) {
        return Some((direct.value.clone(), direct.important));
    }
    let longhands = shorthand_longhands(canon)?;
    let mut vals: Vec<&str> = Vec::with_capacity(longhands.len());
    let mut expected_imp: Option<bool> = None;
    for &lh in longhands {
        let d = decls.iter().find(|d| d.property == lh)?;
        if let Some(imp) = expected_imp {
            if d.important != imp {
                return None;
            }
        } else {
            expected_imp = Some(d.important);
        }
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
        | "place-items"
        | "place-self" => {
            if vals[0] == vals[1] {
                vals[0].to_owned()
            } else {
                format!("{} {}", vals[0], vals[1])
            }
        }
        "place-content" => serialize_place_content(vals[0], vals[1]),
        _ => return None,
    };
    Some((serialized, imp))
}

/// Serializes a CSSOM declaration list into canonical `cssText` / `style=""` text per CSSOM §6.7.2,
/// collapsing complete matching longhand groups back into their shortest shorthand form.
pub fn serialize_cssom_declarations(decls: &[Declaration]) -> String {
    let mut consumed = vec![false; decls.len()];
    let mut out = Vec::with_capacity(decls.len());

    for i in 0..decls.len() {
        if consumed[i] {
            continue;
        }
        let d = &decls[i];
        let mut collapsed = false;
        for &sh in SERIALIZABLE_SHORTHANDS {
            let Some(longhands) = shorthand_longhands(sh) else {
                continue;
            };
            if !longhands.contains(&d.property.as_str()) {
                continue;
            }
            // Verify all constituent longhands are still unconsumed.
            let mut indices = Vec::with_capacity(longhands.len());
            let mut all_available = true;
            for &lh in longhands {
                if let Some(pos) = decls
                    .iter()
                    .enumerate()
                    .position(|(idx, item)| !consumed[idx] && item.property == lh)
                {
                    indices.push(pos);
                } else {
                    all_available = false;
                    break;
                }
            }
            if !all_available {
                continue;
            }
            if let Some((val, imp)) = serialize_shorthand(sh, decls) {
                for idx in indices {
                    consumed[idx] = true;
                }
                let prio = if imp { " !important" } else { "" };
                out.push(format!("{sh}: {val}{prio};"));
                collapsed = true;
                break;
            }
        }
        if !collapsed {
            consumed[i] = true;
            let prio = if d.important { " !important" } else { "" };
            out.push(format!("{}: {}{prio};", d.property, d.value));
        }
    }

    out.join(" ")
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
