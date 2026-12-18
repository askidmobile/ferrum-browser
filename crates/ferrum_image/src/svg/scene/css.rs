//! Standalone SVG `<style>` CSS parser, selector matcher, and cascade resolver.
//!
//! Applies `<style>` stylesheet rules and inline `style="..."` declarations over
//! XML presentation attributes in CSS/SVG cascade order:
//! presentation attributes < normal `<style>` rules (by specificity & source order)
//! < normal inline `style` < `!important` `<style>` rules < `!important` inline `style`.

use super::*;
use ferrum_css::{
    MediaViewport, Specificity,
    parser::matches_media_query,
    selector::{AttrMatcher, AttrOp, Combinator, ComplexSelector, CompoundSelector, PseudoClass},
};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

pub(super) const MAX_STYLE_BYTES: usize = 1 << 20;
const MAX_STYLE_RULES: usize = 16_384;
const MAX_SVG_CSS_MATERIALIZED_BYTES: usize = 4 * 1024 * 1024;
const MAX_MATCH_WORK: usize = 2_000_000;
const MAX_SVG_ATTRS: usize = 262_144;
const MAX_CASCADED_BYTES: usize = 8 * 1024 * 1024;

pub(super) struct StyleBlock {
    pub(super) media: Option<String>,
    pub(super) css: String,
}

/// Returns true for `<style>` elements with omitted, empty, or `text/css` MIME type.
pub(super) fn is_css_style_type(attrs: &[(String, String)]) -> bool {
    match get_attr(attrs, "type") {
        None => true,
        Some(raw) => {
            let mime = raw.split(';').next().unwrap_or("").trim();
            mime.is_empty() || mime.eq_ignore_ascii_case("text/css")
        }
    }
}

/// Attributes that identify XML structure or geometry and must not be overwritten by CSS rules.
pub(super) fn is_protected_attr(prop: &str) -> bool {
    matches!(
        prop,
        "id" | "class" | "href" | "xlink:href" | "d" | "style"
    )
}

fn is_valid_svg_transform(value: &str) -> bool {
    if value.eq_ignore_ascii_case("none") {
        return true;
    }
    let mut rest = value.trim();
    let mut seen = false;
    while !rest.is_empty() {
        let Some(open) = rest.find('(') else {
            return false;
        };
        let name = rest[..open]
            .trim()
            .trim_start_matches(',')
            .trim()
            .to_ascii_lowercase();
        let Some(close) = rest[open + 1..].find(')') else {
            return false;
        };
        let args = parse_numbers(&rest[open + 1..open + 1 + close]);
        let ok = match name.as_str() {
            "translate" | "scale" | "rotate" | "skewx" | "skewy" => !args.is_empty(),
            "matrix" => args.len() >= 6,
            _ => false,
        };
        if !ok {
            return false;
        }
        seen = true;
        rest = rest[open + 1 + close + 1..].trim();
    }
    seen
}

/// Validates declaration values for supported SVG presentation properties before cascade
/// selection so invalid declarations cannot erase valid XML attributes or earlier fallbacks.
fn is_valid_css_value(property: &str, raw_value: &str) -> bool {
    let value = raw_value.trim();
    if value.is_empty() {
        return false;
    }
    if value.eq_ignore_ascii_case("inherit") {
        return true;
    }
    match property {
        "fill" | "stroke" => {
            value.eq_ignore_ascii_case("none")
                || fragment(value).is_some()
                || parse_svg_paint(value, [0, 0, 0, 255]).is_some()
        }
        "color" | "stop-color" => {
            !value.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("url("))
                && parse_svg_paint(value, [0, 0, 0, 255]).is_some()
        }
        "fill-rule" | "clip-rule" => {
            value.eq_ignore_ascii_case("evenodd") || value.eq_ignore_ascii_case("nonzero")
        }
        "stroke-width" => size(value, 100.0).is_some_and(|w| w >= 0.0),
        "stroke-linecap" => {
            value.eq_ignore_ascii_case("butt")
                || value.eq_ignore_ascii_case("round")
                || value.eq_ignore_ascii_case("square")
        }
        "stroke-dashoffset" => size(value, 100.0).is_some(),
        "stroke-dasharray" => {
            value.eq_ignore_ascii_case("none")
                || value
                    .split(|c: char| c == ',' || c.is_ascii_whitespace())
                    .filter(|s| !s.is_empty())
                    .all(|tok| size(tok, 100.0).is_some_and(|v| v >= 0.0))
        }
        "opacity" | "fill-opacity" | "stroke-opacity" | "stop-opacity" => {
            let num = value.strip_suffix('%').unwrap_or(value).trim();
            num.parse::<f32>().ok().is_some_and(|v| v.is_finite())
        }
        "font-size" => parse_svg_font_size(value, 16.0).is_some(),
        "text-anchor" => {
            value.eq_ignore_ascii_case("start")
                || value.eq_ignore_ascii_case("middle")
                || value.eq_ignore_ascii_case("end")
        }
        "dominant-baseline" | "alignment-baseline" => matches!(
            value.to_ascii_lowercase().as_str(),
            "auto"
                | "alphabetic"
                | "baseline"
                | "ideographic"
                | "text-bottom"
                | "text-after-edge"
                | "middle"
                | "central"
                | "hanging"
                | "text-top"
                | "text-before-edge"
                | "before-edge"
                | "mathematical"
        ),
        "display" => matches!(
            value.to_ascii_lowercase().as_str(),
            "none"
                | "inline"
                | "block"
                | "inline-block"
                | "flex"
                | "inline-flex"
                | "grid"
                | "inline-grid"
                | "table"
                | "table-row"
                | "table-cell"
                | "list-item"
                | "contents"
                | "flow-root"
                | "run-in"
        ),
        "visibility" => {
            value.eq_ignore_ascii_case("visible")
                || value.eq_ignore_ascii_case("hidden")
                || value.eq_ignore_ascii_case("collapse")
        }
        "clip-path" | "mask" => {
            value.eq_ignore_ascii_case("none") || fragment(value).is_some()
        }
        "mask-type" => {
            value.eq_ignore_ascii_case("luminance") || value.eq_ignore_ascii_case("alpha")
        }
        "transform" => is_valid_svg_transform(value),
        "width" | "height" | "border-radius" => size(value, 100.0).is_some_and(|v| v >= 0.0),
        "x" | "y" => size(value, 100.0).is_some(),
        _ => true,
    }
}

/// Reads the body of an open `<style>` element up to its matching `</style>` closing tag
/// in strictly linear O(N) time, preserving `<![CDATA[...]]>` verbatim, skipping XML
/// comments `<!--...-->`, and decoding XML entities in regular character data.
pub(super) fn read_style_block(remaining: &mut &str, budget: &mut usize) -> String {
    let mut out = String::new();
    let s = *remaining;
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut seg_start = 0usize;

    let append_raw = |out: &mut String, seg: &str, budget: &mut usize| {
        if seg.is_empty() || *budget == 0 {
            return;
        }
        if seg.len() <= *budget {
            out.push_str(seg);
            *budget -= seg.len();
        } else {
            let mut cut = *budget;
            while cut > 0 && !seg.is_char_boundary(cut) {
                cut -= 1;
            }
            out.push_str(&seg[..cut]);
            *budget = 0;
        }
    };

    let append_decoded = |out: &mut String, seg: &str, budget: &mut usize| {
        if seg.is_empty() || *budget == 0 {
            return;
        }
        if seg.contains('&') {
            let decoded = decode_entities(seg);
            append_raw(out, &decoded, budget);
        } else {
            append_raw(out, seg, budget);
        }
    };

    while i < bytes.len() {
        let Some(rel) = s[i..].find('<') else {
            append_decoded(&mut out, &s[seg_start..], budget);
            *remaining = "";
            return out;
        };
        let lt = i + rel;
        let tail = &s[lt..];

        if let Some(after_open) = tail.strip_prefix("<![CDATA[") {
            append_decoded(&mut out, &s[seg_start..lt], budget);
            if let Some((cdata, rest)) = after_open.split_once("]]>") {
                append_raw(&mut out, cdata, budget);
                let consumed = s.len() - rest.len();
                i = consumed;
                seg_start = consumed;
                continue;
            }
            append_raw(&mut out, after_open, budget);
            *remaining = "";
            return out;
        }

        if let Some(after_open) = tail.strip_prefix("<!--") {
            append_decoded(&mut out, &s[seg_start..lt], budget);
            if let Some((_, rest)) = after_open.split_once("-->") {
                let consumed = s.len() - rest.len();
                i = consumed;
                seg_start = consumed;
                continue;
            }
            *remaining = "";
            return out;
        }

        if bytes.get(lt + 1) == Some(&b'/') {
            // Single-pass closing-tag scan: never scan past a nested `<`, guaranteeing O(N) time.
            let mut p = lt + 2;
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            let name_start = p;
            while p < bytes.len()
                && !matches!(bytes[p], b'<' | b'>' | b' ' | b'\t' | b'\r' | b'\n')
            {
                p += 1;
            }
            let close_name = &s[name_start..p];
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if bytes.get(p) == Some(&b'>') {
                let local = close_name.rsplit(':').next().unwrap_or("");
                if local.eq_ignore_ascii_case("style") {
                    append_decoded(&mut out, &s[seg_start..lt], budget);
                    *remaining = &s[p + 1..];
                    return out;
                }
                i = p + 1;
                continue;
            }
            // Stopped at `<` or EOF; resume directly from `p` so bytes are never rescanned.
            i = p.max(lt + 2);
            continue;
        }

        i = lt + 1;
    }

    append_decoded(&mut out, &s[seg_start..], budget);
    *remaining = "";
    out
}

/// Cascade priority tuple ordered from lowest to highest precedence:
/// normal `<style>` < normal inline `style` < `!important` `<style>` < `!important` inline `style`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct CascadeKey {
    important: bool,
    is_inline: bool,
    specificity: Specificity,
    order: usize,
}

struct OrderedDecl {
    property: String,
    value: String,
    important: bool,
    order: usize,
}

struct IndexedRule {
    selectors: Vec<ComplexSelector>,
    declarations: Vec<OrderedDecl>,
}

/// Precomputed 1-based sibling indices (O(N) build, O(1) lookup) to avoid quadratic
/// sibling scans when matching `:nth-child`, `:nth-of-type`, and related selectors.
struct SiblingIndex {
    child_from_start: Vec<i32>,
    child_from_end: Vec<i32>,
    type_from_start: Vec<i32>,
    type_from_end: Vec<i32>,
}

impl SiblingIndex {
    fn build(nodes: &[Element], parents: &[Option<usize>]) -> Self {
        let n = nodes.len();
        let mut child_from_start = vec![0i32; n];
        let mut child_from_end = vec![0i32; n];
        let mut type_from_start = vec![0i32; n];
        let mut type_from_end = vec![0i32; n];
        let mut parent_elem_totals = vec![0i32; n];
        let mut parent_type_totals: HashMap<(usize, &str), i32> = HashMap::new();

        for id in 0..n {
            if nodes[id].name == "#text" {
                continue;
            }
            if let Some(p) = parents[id] {
                parent_elem_totals[p] += 1;
                child_from_start[id] = parent_elem_totals[p];
                let entry = parent_type_totals
                    .entry((p, nodes[id].name.as_str()))
                    .or_insert(0);
                *entry += 1;
                type_from_start[id] = *entry;
            }
        }

        for id in 0..n {
            if nodes[id].name == "#text" {
                continue;
            }
            if let Some(p) = parents[id] {
                child_from_end[id] = parent_elem_totals[p] - child_from_start[id] + 1;
                let total_type = parent_type_totals[&(p, nodes[id].name.as_str())];
                type_from_end[id] = total_type - type_from_start[id] + 1;
            }
        }

        Self {
            child_from_start,
            child_from_end,
            type_from_start,
            type_from_end,
        }
    }
}

fn selector_needs_sibling_index(sel: &ComplexSelector) -> bool {
    sel.parts
        .iter()
        .any(|p| p.pseudos.iter().any(pseudo_needs_sibling_index))
}

fn pseudo_needs_sibling_index(pseudo: &PseudoClass) -> bool {
    match pseudo {
        PseudoClass::FirstChild
        | PseudoClass::LastChild
        | PseudoClass::OnlyChild
        | PseudoClass::FirstOfType
        | PseudoClass::LastOfType
        | PseudoClass::OnlyOfType
        | PseudoClass::NthChild(_, _)
        | PseudoClass::NthLastChild(_, _)
        | PseudoClass::NthOfType(_, _)
        | PseudoClass::NthLastOfType(_, _) => true,
        PseudoClass::Not(list) | PseudoClass::Is(list) | PseudoClass::Where(list) => {
            list.iter().any(selector_needs_sibling_index)
        }
        _ => false,
    }
}

/// Resolves inline `style="..."` declarations onto `attrs` in cascade order
/// (respecting `!important` and overriding conflicting XML presentation attributes).
pub(super) fn apply_inline_only(attrs: &mut Attrs) {
    let Some(inline) = get_attr(attrs, "style")
        .filter(|s| s.len() <= 65536)
        .map(str::to_owned)
    else {
        return;
    };
    let mut winners: HashMap<Cow<'_, str>, (CascadeKey, Cow<'_, str>)> = HashMap::new();
    for (idx, decl) in ferrum_css::parse_declarations(&inline).into_iter().enumerate() {
        if is_protected_attr(&decl.property) || !is_valid_css_value(&decl.property, &decl.value) {
            continue;
        }
        let key = CascadeKey {
            important: decl.important,
            is_inline: true,
            specificity: Specificity::default(),
            order: idx,
        };
        insert_winner(
            &mut winners,
            Cow::Owned(decl.property),
            key,
            Cow::Owned(decl.value),
        );
    }
    if !winners.is_empty() {
        let mut entries: Vec<(String, String)> = winners
            .into_iter()
            .map(|(prop, (_, val))| (prop.into_owned(), val.into_owned()))
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        commit_entries(attrs, entries);
    }
}

struct MatchTree<'a> {
    nodes: &'a [Element],
    parents: &'a [Option<usize>],
    prev_sib: &'a [Option<usize>],
    has_char_data: &'a [bool],
    class_sets: Vec<Option<HashSet<&'a str>>>,
    siblings: Option<&'a SiblingIndex>,
}

fn dedup_compound(comp: &mut CompoundSelector) {
    if comp.classes.len() > 1 {
        let mut seen: HashSet<String> = HashSet::with_capacity(comp.classes.len());
        comp.classes.retain(|cls| seen.insert(cls.clone()));
    }
    if comp.attrs.len() > 1 {
        let mut seen: HashSet<(String, std::mem::Discriminant<AttrOp>, String, bool)> =
            HashSet::with_capacity(comp.attrs.len());
        comp.attrs.retain(|attr| {
            seen.insert((
                attr.name.clone(),
                std::mem::discriminant(&attr.op),
                attr.value.clone(),
                attr.case_insensitive,
            ))
        });
    }
    for pseudo in &mut comp.pseudos {
        match pseudo {
            PseudoClass::Not(list) | PseudoClass::Is(list) | PseudoClass::Where(list) => {
                for sel in list {
                    dedup_selector(sel);
                }
            }
            _ => {}
        }
    }
}

fn dedup_selector(sel: &mut ComplexSelector) {
    for part in &mut sel.parts {
        dedup_compound(part);
    }
}

/// Parses `<style>` blocks, matches selectors against the parsed SVG tree, and applies
/// winning CSS + inline declarations onto each element's attributes in cascade order.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_stylesheets_and_inline(
    nodes: &mut [Element],
    parents: &[Option<usize>],
    prev_sib: &[Option<usize>],
    has_char_data: &[bool],
    blocks: &[StyleBlock],
    requested_size: (Option<u32>, Option<u32>),
    attr_count: &mut usize,
) -> Result<(), String> {
    if blocks.is_empty() {
        return apply_inline_all(nodes, attr_count);
    }

    let viewport = root_viewport(&nodes[0], requested_size);
    let mut rules: Vec<IndexedRule> = Vec::new();
    let mut decl_order = 0usize;
    let mut css_budget = MAX_SVG_CSS_MATERIALIZED_BYTES;

    for block in blocks {
        let max_rules = MAX_STYLE_RULES.saturating_sub(rules.len());
        if max_rules == 0 || css_budget == 0 {
            break;
        }
        if let Some(media) = block.media.as_deref()
            && !media.trim().is_empty()
            && !matches_media_query(media, viewport)
        {
            continue;
        }
        let sheet =
            ferrum_css::parser::parse_stylesheet_with_limits(&block.css, max_rules, &mut css_budget);
        for rule in sheet.rules {
            if rules.len() >= MAX_STYLE_RULES {
                break;
            }
            if !rule.containers.is_empty() {
                continue;
            }
            if let Some(cond) = rule.media_condition.as_deref()
                && !matches_media_query(cond, viewport)
            {
                continue;
            }
            let mut selectors: Vec<ComplexSelector> = rule
                .selectors
                .into_iter()
                .filter(|s| s.pseudo_element.is_none() && !s.parts.is_empty())
                .collect();
            if selectors.is_empty() {
                continue;
            }
            for sel in &mut selectors {
                dedup_selector(sel);
            }
            // Deduplicate repeated declarations within the same rule so repeated properties
            // cannot multiply work across matching elements. Within a single rule every
            // declaration shares the same specificity, so only the highest `(important, order)`
            // declaration per property can ever win.
            let mut rule_winners: HashMap<String, (bool, usize, String)> = HashMap::new();
            for d in rule.declarations {
                if is_protected_attr(&d.property) || !is_valid_css_value(&d.property, &d.value) {
                    continue;
                }
                let order = decl_order;
                decl_order = decl_order.saturating_add(1);
                match rule_winners.get_mut(&d.property) {
                    Some((existing_imp, existing_ord, existing_val)) => {
                        if (d.important, order) > (*existing_imp, *existing_ord) {
                            *existing_imp = d.important;
                            *existing_ord = order;
                            *existing_val = d.value;
                        }
                    }
                    None => {
                        rule_winners.insert(d.property, (d.important, order, d.value));
                    }
                }
            }
            if rule_winners.is_empty() {
                continue;
            }
            let mut declarations: Vec<OrderedDecl> = rule_winners
                .into_iter()
                .map(|(property, (important, order, value))| OrderedDecl {
                    property,
                    value,
                    important,
                    order,
                })
                .collect();
            declarations.sort_by_key(|d| d.order);
            rules.push(IndexedRule {
                selectors,
                declarations,
            });
        }
    }

    if rules.is_empty() {
        return apply_inline_all(nodes, attr_count);
    }

    let siblings = rules
        .iter()
        .any(|r| r.selectors.iter().any(selector_needs_sibling_index))
        .then(|| SiblingIndex::build(nodes, parents));

    // Bucket selectors by their rightmost compound key so large SVGs don't scan every rule.
    let mut by_id: HashMap<&str, Vec<(usize, usize)>> = HashMap::new();
    let mut by_class: HashMap<&str, Vec<(usize, usize)>> = HashMap::new();
    let mut by_tag: HashMap<&str, Vec<(usize, usize)>> = HashMap::new();
    let mut universal: Vec<(usize, usize)> = Vec::new();

    for (rule_idx, rule) in rules.iter().enumerate() {
        for (sel_idx, sel) in rule.selectors.iter().enumerate() {
            let key_part = sel.parts.last().unwrap();
            if let Some(id) = key_part.id.as_deref() {
                by_id.entry(id).or_default().push((rule_idx, sel_idx));
            } else if let Some(cls) = key_part.classes.first().map(String::as_str) {
                by_class.entry(cls).or_default().push((rule_idx, sel_idx));
            } else if let Some(tag) = key_part.tag.as_deref() {
                by_tag.entry(tag).or_default().push((rule_idx, sel_idx));
            } else {
                universal.push((rule_idx, sel_idx));
            }
        }
    }

    // Precompute deduplicated class-token sets once per element (including `<style>` so
    // sibling/ancestor combinators like `style.marker + rect` match cleanly) in O(class bytes).
    let class_sets: Vec<Option<HashSet<&str>>> = nodes
        .iter()
        .map(|el| {
            if el.name == "#text" {
                return None;
            }
            let raw = get_attr(&el.attrs, "class")?;
            let set: HashSet<&str> = raw.split_ascii_whitespace().collect();
            (!set.is_empty()).then_some(set)
        })
        .collect();

    // Match against the raw XML tree first so CSS mutations never affect attribute selectors.
    // Rule strings are borrowed during matching and checked against MAX_CASCADED_BYTES before
    // cloning, preventing memory amplification from large values matching thousands of nodes.
    let tree = MatchTree {
        nodes,
        parents,
        prev_sib,
        has_char_data,
        class_sets,
        siblings: siblings.as_ref(),
    };
    let mut work = MAX_MATCH_WORK;
    let mut cascaded_bytes = 0usize;
    let mut projected_attrs = *attr_count;
    let mut updates: Vec<(usize, Vec<(String, String)>)> = Vec::new();

    for id in 0..tree.nodes.len() {
        let el = &tree.nodes[id];
        if el.name == "#text" || el.name == "style" {
            continue;
        }

        let mut winners: HashMap<Cow<'_, str>, (CascadeKey, Cow<'_, str>)> = HashMap::new();

        if work > 0 {
            if let Some(el_id) = get_attr(&el.attrs, "id")
                && let Some(list) = by_id.get(el_id)
            {
                apply_bucket(&tree, &rules, id, list, &mut work, &mut winners);
            }
            if work > 0
                && let Some(classes) = tree.class_sets[id].as_ref()
            {
                for &cls in classes {
                    if work == 0 {
                        break;
                    }
                    work -= 1;
                    if let Some(list) = by_class.get(cls) {
                        apply_bucket(&tree, &rules, id, list, &mut work, &mut winners);
                    }
                }
            }
            if work > 0
                && let Some(list) = by_tag.get(el.name.as_str())
            {
                apply_bucket(&tree, &rules, id, list, &mut work, &mut winners);
            }
            if work > 0 && !universal.is_empty() {
                apply_bucket(&tree, &rules, id, &universal, &mut work, &mut winners);
            }
        }

        if let Some(inline) = get_attr(&el.attrs, "style").filter(|s| s.len() <= 65536) {
            for (idx, decl) in ferrum_css::parse_declarations(inline).into_iter().enumerate() {
                if is_protected_attr(&decl.property)
                    || !is_valid_css_value(&decl.property, &decl.value)
                {
                    continue;
                }
                let key = CascadeKey {
                    important: decl.important,
                    is_inline: true,
                    specificity: Specificity::default(),
                    order: idx,
                };
                insert_winner(
                    &mut winners,
                    Cow::Owned(decl.property),
                    key,
                    Cow::Owned(decl.value),
                );
            }
        }

        if !winners.is_empty() {
            let replaced = el
                .attrs
                .iter()
                .filter(|(k, _)| winners.contains_key(k.to_ascii_lowercase().as_str()))
                .count();
            projected_attrs = projected_attrs.saturating_sub(replaced) + winners.len();
            if projected_attrs > MAX_SVG_ATTRS {
                return Err("too many SVG attributes".into());
            }

            let bytes_needed: usize = winners
                .iter()
                .map(|(prop, (_, val))| prop.len().saturating_add(val.len()))
                .sum();
            cascaded_bytes = cascaded_bytes.saturating_add(bytes_needed);
            if cascaded_bytes > MAX_CASCADED_BYTES {
                return Err("SVG style byte limit exceeded".into());
            }

            let mut entries: Vec<(String, String)> = Vec::with_capacity(winners.len());
            for (prop, (_, val)) in winners {
                entries.push((prop.into_owned(), val.into_owned()));
            }
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            updates.push((id, entries));
        }
    }

    for (id, entries) in updates {
        let attrs = &mut nodes[id].attrs;
        let before = attrs.len();
        commit_entries(attrs, entries);
        *attr_count = attr_count.saturating_sub(before) + attrs.len();
        if *attr_count > MAX_SVG_ATTRS {
            return Err("too many SVG attributes".into());
        }
    }

    Ok(())
}

fn apply_bucket<'a>(
    tree: &MatchTree<'_>,
    rules: &'a [IndexedRule],
    id: usize,
    bucket: &[(usize, usize)],
    work: &mut usize,
    winners: &mut HashMap<Cow<'a, str>, (CascadeKey, Cow<'a, str>)>,
) {
    for &(rule_idx, sel_idx) in bucket {
        if *work == 0 {
            break;
        }
        let rule = &rules[rule_idx];
        let sel = &rule.selectors[sel_idx];
        if matches_complex(tree, id, sel, work) {
            for decl in &rule.declarations {
                if *work == 0 {
                    break;
                }
                *work -= 1;
                let key = CascadeKey {
                    important: decl.important,
                    is_inline: false,
                    specificity: sel.specificity,
                    order: decl.order,
                };
                insert_winner(
                    winners,
                    Cow::Borrowed(decl.property.as_str()),
                    key,
                    Cow::Borrowed(decl.value.as_str()),
                );
            }
        }
    }
}

fn apply_inline_all(nodes: &mut [Element], attr_count: &mut usize) -> Result<(), String> {
    for node in nodes.iter_mut() {
        if node.name == "#text" || node.name == "style" {
            continue;
        }
        let before = node.attrs.len();
        apply_inline_only(&mut node.attrs);
        *attr_count = attr_count.saturating_sub(before) + node.attrs.len();
        if *attr_count > MAX_SVG_ATTRS {
            return Err("too many SVG attributes".into());
        }
    }
    Ok(())
}

fn insert_winner<'a>(
    winners: &mut HashMap<Cow<'a, str>, (CascadeKey, Cow<'a, str>)>,
    property: Cow<'a, str>,
    key: CascadeKey,
    value: Cow<'a, str>,
) {
    match winners.get_mut(&property) {
        Some((existing_key, existing_val)) => {
            if key > *existing_key {
                *existing_key = key;
                *existing_val = value;
            }
        }
        None => {
            winners.insert(property, (key, value));
        }
    }
}

fn commit_entries(attrs: &mut Attrs, entries: Vec<(String, String)>) {
    attrs.retain(|(k, _)| {
        let lower = k.to_ascii_lowercase();
        entries
            .binary_search_by(|(prop, _)| prop.as_str().cmp(lower.as_str()))
            .is_err()
    });
    attrs.extend(entries);
}

fn root_viewport(root: &Element, requested: (Option<u32>, Option<u32>)) -> MediaViewport {
    let vb = geometry::view_box(root);
    let initial = vb.unwrap_or([0., 0., 64., 64.]);
    let intrinsic_w = root.length("width", initial[2], initial[2]).max(1.);
    let intrinsic_h = root.length("height", initial[3], initial[3]).max(1.);
    let w = requested
        .0
        .unwrap_or_else(|| intrinsic_w.round() as u32)
        .clamp(1, 2048) as f32;
    let h = requested
        .1
        .unwrap_or_else(|| intrinsic_h.round() as u32)
        .clamp(1, 2048) as f32;
    MediaViewport {
        width: w,
        height: h,
        dark_mode: false,
        reduced_motion: false,
    }
}

fn matches_complex(
    tree: &MatchTree<'_>,
    id: usize,
    sel: &ComplexSelector,
    work: &mut usize,
) -> bool {
    if sel.pseudo_element.is_some() || sel.parts.is_empty() {
        return false;
    }
    matches_from(
        tree,
        id,
        &sel.parts,
        &sel.combinators,
        sel.parts.len() - 1,
        0,
        work,
    )
}

fn matches_from(
    tree: &MatchTree<'_>,
    id: usize,
    parts: &[CompoundSelector],
    combinators: &[Combinator],
    idx: usize,
    depth: usize,
    work: &mut usize,
) -> bool {
    if depth > 128 || *work == 0 {
        return false;
    }
    if !matches_compound(tree, id, &parts[idx], depth, work) {
        return false;
    }
    if idx == 0 {
        return true;
    }
    match combinators[idx - 1] {
        Combinator::Child => tree.parents[id]
            .is_some_and(|p| matches_from(tree, p, parts, combinators, idx - 1, depth + 1, work)),
        Combinator::Descendant => {
            let mut anc = tree.parents[id];
            while let Some(p) = anc {
                if *work == 0 {
                    return false;
                }
                if matches_from(tree, p, parts, combinators, idx - 1, depth + 1, work) {
                    return true;
                }
                anc = tree.parents[p];
            }
            false
        }
        Combinator::NextSibling => tree.prev_sib[id]
            .is_some_and(|s| matches_from(tree, s, parts, combinators, idx - 1, depth + 1, work)),
        Combinator::SubsequentSibling => {
            let mut sib = tree.prev_sib[id];
            while let Some(s) = sib {
                if *work == 0 {
                    return false;
                }
                if matches_from(tree, s, parts, combinators, idx - 1, depth + 1, work) {
                    return true;
                }
                sib = tree.prev_sib[s];
            }
            false
        }
    }
}

fn matches_compound(
    tree: &MatchTree<'_>,
    id: usize,
    comp: &CompoundSelector,
    depth: usize,
    work: &mut usize,
) -> bool {
    if *work == 0 {
        return false;
    }
    *work -= 1;
    let el = &tree.nodes[id];
    if el.name == "#text" {
        return false;
    }
    if let Some(tag) = comp.tag.as_deref()
        && el.name != tag
    {
        return false;
    }
    if let Some(want_id) = comp.id.as_deref()
        && get_attr(&el.attrs, "id") != Some(want_id)
    {
        return false;
    }
    if !comp.classes.is_empty() {
        let Some(classes) = tree.class_sets[id].as_ref() else {
            return false;
        };
        for want_cls in &comp.classes {
            if *work == 0 {
                return false;
            }
            *work -= 1;
            if !classes.contains(want_cls.as_str()) {
                return false;
            }
        }
    }
    for attr in &comp.attrs {
        if !matches_attr(&el.attrs, attr, work) {
            return false;
        }
    }
    for pseudo in &comp.pseudos {
        if *work == 0 {
            return false;
        }
        *work -= 1;
        if !matches_pseudo(tree, id, pseudo, depth, work) {
            return false;
        }
    }
    true
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str, work: &mut usize) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return false;
    }
    if !charge_work(work, h.len().saturating_add(n.len()) / 8) {
        return false;
    }
    if n.len() <= 8 {
        return h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    // Linear-time KMP over ASCII-lowercased bytes: strictly O(|h| + |n|) worst-case.
    let mut lps = vec![0u32; n.len()];
    let mut len = 0usize;
    let mut i = 1usize;
    while i < n.len() {
        if n[i].to_ascii_lowercase() == n[len].to_ascii_lowercase() {
            len += 1;
            lps[i] = len as u32;
            i += 1;
        } else if len != 0 {
            len = lps[len - 1] as usize;
        } else {
            lps[i] = 0;
            i += 1;
        }
    }
    let mut hi = 0usize;
    let mut ni = 0usize;
    while hi < h.len() {
        if h[hi].to_ascii_lowercase() == n[ni].to_ascii_lowercase() {
            hi += 1;
            ni += 1;
            if ni == n.len() {
                return true;
            }
        } else if ni != 0 {
            ni = lps[ni - 1] as usize;
        } else {
            hi += 1;
        }
    }
    false
}

fn charge_work(work: &mut usize, cost: usize) -> bool {
    let cost = cost.max(1);
    if *work < cost {
        *work = 0;
        return false;
    }
    *work -= cost;
    true
}

fn matches_attr(attrs: &[(String, String)], matcher: &AttrMatcher, work: &mut usize) -> bool {
    if !charge_work(work, 1 + attrs.len() / 32) {
        return false;
    }
    let Some(actual) = get_attr(attrs, &matcher.name) else {
        return false;
    };
    let eq = |a: &str, b: &str| {
        if matcher.case_insensitive {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    match matcher.op {
        AttrOp::Exists => true,
        AttrOp::Equals => {
            if !charge_work(work, matcher.value.len() / 64) {
                return false;
            }
            eq(actual, &matcher.value)
        }
        AttrOp::Includes => {
            if matcher.value.is_empty() {
                return false;
            }
            for tok in actual.split_ascii_whitespace() {
                if *work == 0 {
                    return false;
                }
                *work -= 1;
                if eq(tok, &matcher.value) {
                    return true;
                }
            }
            false
        }
        AttrOp::DashMatch => {
            if !charge_work(work, matcher.value.len() / 64) {
                return false;
            }
            eq(actual, &matcher.value)
                || (actual.len() > matcher.value.len()
                    && actual.as_bytes()[matcher.value.len()] == b'-'
                    && eq(&actual[..matcher.value.len()], &matcher.value))
        }
        AttrOp::Prefix => {
            if !charge_work(work, matcher.value.len() / 64) {
                return false;
            }
            !matcher.value.is_empty()
                && actual.len() >= matcher.value.len()
                && actual.is_char_boundary(matcher.value.len())
                && eq(&actual[..matcher.value.len()], &matcher.value)
        }
        AttrOp::Suffix => {
            if !charge_work(work, matcher.value.len() / 64) {
                return false;
            }
            !matcher.value.is_empty()
                && actual.len() >= matcher.value.len()
                && actual.is_char_boundary(actual.len() - matcher.value.len())
                && eq(&actual[actual.len() - matcher.value.len()..], &matcher.value)
        }
        AttrOp::Substring => {
            if matcher.value.is_empty() {
                return false;
            }
            if matcher.case_insensitive {
                contains_ignore_ascii_case(actual, &matcher.value, work)
            } else {
                if !charge_work(work, actual.len().saturating_add(matcher.value.len()) / 16) {
                    return false;
                }
                actual.contains(&matcher.value)
            }
        }
    }
}

fn nth_matches(a: i32, b: i32, index_1based: i32) -> bool {
    let a = i64::from(a);
    let b = i64::from(b);
    let pos = i64::from(index_1based);
    if a == 0 {
        pos == b
    } else {
        let diff = pos - b;
        diff % a == 0 && diff / a >= 0
    }
}

fn matches_pseudo(
    tree: &MatchTree<'_>,
    id: usize,
    pseudo: &PseudoClass,
    depth: usize,
    work: &mut usize,
) -> bool {
    if depth > 32 {
        return false;
    }
    match pseudo {
        PseudoClass::Root => id == 0,
        PseudoClass::FirstChild => tree.siblings.is_some_and(|s| s.child_from_start[id] == 1),
        PseudoClass::LastChild => tree.siblings.is_some_and(|s| s.child_from_end[id] == 1),
        PseudoClass::OnlyChild => tree
            .siblings
            .is_some_and(|s| s.child_from_start[id] == 1 && s.child_from_end[id] == 1),
        PseudoClass::FirstOfType => tree.siblings.is_some_and(|s| s.type_from_start[id] == 1),
        PseudoClass::LastOfType => tree.siblings.is_some_and(|s| s.type_from_end[id] == 1),
        PseudoClass::OnlyOfType => tree
            .siblings
            .is_some_and(|s| s.type_from_start[id] == 1 && s.type_from_end[id] == 1),
        PseudoClass::NthChild(a, b) => tree.siblings.is_some_and(|s| {
            let idx = s.child_from_start[id];
            idx > 0 && nth_matches(*a, *b, idx)
        }),
        PseudoClass::NthLastChild(a, b) => tree.siblings.is_some_and(|s| {
            let idx = s.child_from_end[id];
            idx > 0 && nth_matches(*a, *b, idx)
        }),
        PseudoClass::NthOfType(a, b) => tree.siblings.is_some_and(|s| {
            let idx = s.type_from_start[id];
            idx > 0 && nth_matches(*a, *b, idx)
        }),
        PseudoClass::NthLastOfType(a, b) => tree.siblings.is_some_and(|s| {
            let idx = s.type_from_end[id];
            idx > 0 && nth_matches(*a, *b, idx)
        }),
        PseudoClass::Empty => !tree.has_char_data[id] && tree.nodes[id].end == id + 1,
        PseudoClass::Not(list) => !list
            .iter()
            .any(|s| matches_complex(tree, id, s, work)),
        PseudoClass::Is(list) | PseudoClass::Where(list) => list
            .iter()
            .any(|s| matches_complex(tree, id, s, work)),
        _ => false,
    }
}
