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
use std::collections::HashMap;

pub(super) const MAX_STYLE_BYTES: usize = 1 << 20;
const MAX_STYLE_RULES: usize = 16_384;
const MAX_MATCH_WORK: usize = 2_000_000;
const MAX_SVG_ATTRS: usize = 262_144;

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

/// Reads the body of an open `<style>` element up to its matching `</style>` closing tag,
/// preserving `<![CDATA[...]]>` verbatim, skipping XML comments `<!--...-->`, and decoding
/// XML entities in regular character data.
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

        if let Some(after_slash) = tail.strip_prefix("</")
            && let Some(gt) = after_slash.find('>')
        {
            let close_name = after_slash[..gt].trim();
            let local = close_name.rsplit(':').next().unwrap_or("");
            if local.eq_ignore_ascii_case("style") {
                append_decoded(&mut out, &s[seg_start..lt], budget);
                *remaining = &after_slash[gt + 1..];
                return out;
            }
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

/// Resolves inline `style="..."` declarations onto `attrs` in cascade order
/// (respecting `!important` and overriding conflicting XML presentation attributes).
pub(super) fn apply_inline_only(attrs: &mut Attrs) {
    let Some(inline) = get_attr(attrs, "style")
        .filter(|s| s.len() <= 65536)
        .map(str::to_owned)
    else {
        return;
    };
    let mut winners: HashMap<String, (CascadeKey, String)> = HashMap::new();
    for (idx, decl) in ferrum_css::parse_declarations(&inline).into_iter().enumerate() {
        if is_protected_attr(&decl.property) {
            continue;
        }
        let key = CascadeKey {
            important: decl.important,
            is_inline: true,
            specificity: Specificity::default(),
            order: idx,
        };
        insert_winner(&mut winners, decl.property, key, decl.value);
    }
    if !winners.is_empty() {
        commit_winners(attrs, winners);
    }
}

/// Parses `<style>` blocks, matches selectors against the parsed SVG tree, and applies
/// winning CSS + inline declarations onto each element's attributes in cascade order.
pub(super) fn apply_stylesheets_and_inline(
    nodes: &mut [Element],
    parents: &[Option<usize>],
    prev_sib: &[Option<usize>],
    blocks: &[StyleBlock],
    attr_count: &mut usize,
) -> Result<(), String> {
    if blocks.is_empty() {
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
        return Ok(());
    }

    let viewport = root_viewport(&nodes[0]);
    let mut rules: Vec<IndexedRule> = Vec::new();
    let mut decl_order = 0usize;

    for block in blocks {
        if let Some(media) = block.media.as_deref()
            && !media.trim().is_empty()
            && !matches_media_query(media, viewport)
        {
            continue;
        }
        let sheet = ferrum_css::parse_stylesheet(&block.css);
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
            let selectors: Vec<ComplexSelector> = rule
                .selectors
                .into_iter()
                .filter(|s| s.pseudo_element.is_none() && !s.parts.is_empty())
                .collect();
            if selectors.is_empty() {
                continue;
            }
            let mut declarations = Vec::new();
            for d in rule.declarations {
                if is_protected_attr(&d.property) {
                    continue;
                }
                let order = decl_order;
                decl_order = decl_order.saturating_add(1);
                declarations.push(OrderedDecl {
                    property: d.property,
                    value: d.value,
                    important: d.important,
                    order,
                });
            }
            if declarations.is_empty() {
                continue;
            }
            rules.push(IndexedRule {
                selectors,
                declarations,
            });
        }
    }

    if rules.is_empty() {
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
        return Ok(());
    }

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

    // Match against the raw XML tree first so CSS mutations never affect attribute selectors.
    let mut work = MAX_MATCH_WORK;
    let mut updates: Vec<(usize, HashMap<String, (CascadeKey, String)>)> = Vec::new();
    let mut candidates: Vec<(usize, usize)> = Vec::new();

    for id in 0..nodes.len() {
        let el = &nodes[id];
        if el.name == "#text" || el.name == "style" {
            continue;
        }
        candidates.clear();
        if let Some(el_id) = get_attr(&el.attrs, "id")
            && let Some(list) = by_id.get(el_id)
        {
            candidates.extend_from_slice(list);
        }
        if let Some(class_attr) = get_attr(&el.attrs, "class") {
            for cls in class_attr.split_ascii_whitespace() {
                if let Some(list) = by_class.get(cls) {
                    candidates.extend_from_slice(list);
                }
            }
        }
        if let Some(list) = by_tag.get(el.name.as_str()) {
            candidates.extend_from_slice(list);
        }
        candidates.extend_from_slice(&universal);

        let mut winners: HashMap<String, (CascadeKey, String)> = HashMap::new();

        for &(rule_idx, sel_idx) in &candidates {
            if work == 0 {
                break;
            }
            let rule = &rules[rule_idx];
            let sel = &rule.selectors[sel_idx];
            if matches_complex(nodes, parents, prev_sib, id, sel, &mut work) {
                for decl in &rule.declarations {
                    let key = CascadeKey {
                        important: decl.important,
                        is_inline: false,
                        specificity: sel.specificity,
                        order: decl.order,
                    };
                    insert_winner(&mut winners, decl.property.clone(), key, decl.value.clone());
                }
            }
        }

        if let Some(inline) = get_attr(&el.attrs, "style").filter(|s| s.len() <= 65536) {
            for (idx, decl) in ferrum_css::parse_declarations(inline).into_iter().enumerate() {
                if is_protected_attr(&decl.property) {
                    continue;
                }
                let key = CascadeKey {
                    important: decl.important,
                    is_inline: true,
                    specificity: Specificity::default(),
                    order: idx,
                };
                insert_winner(&mut winners, decl.property, key, decl.value);
            }
        }

        if !winners.is_empty() {
            updates.push((id, winners));
        }
    }

    for (id, winners) in updates {
        let attrs = &mut nodes[id].attrs;
        let before = attrs.len();
        commit_winners(attrs, winners);
        *attr_count = attr_count.saturating_sub(before) + attrs.len();
        if *attr_count > MAX_SVG_ATTRS {
            return Err("too many SVG attributes".into());
        }
    }

    Ok(())
}

fn insert_winner(
    winners: &mut HashMap<String, (CascadeKey, String)>,
    property: String,
    key: CascadeKey,
    value: String,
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

fn commit_winners(attrs: &mut Attrs, winners: HashMap<String, (CascadeKey, String)>) {
    attrs.retain(|(k, _)| {
        let lower = k.to_ascii_lowercase();
        !winners.contains_key(&lower)
    });
    let mut entries: Vec<(String, String)> = winners
        .into_iter()
        .map(|(prop, (_, val))| (prop, val))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    attrs.extend(entries);
}

fn root_viewport(root: &Element) -> MediaViewport {
    let vb = geometry::view_box(root);
    let initial = vb.unwrap_or([0., 0., 64., 64.]);
    let w = root.length("width", initial[2], initial[2]).max(1.);
    let h = root.length("height", initial[3], initial[3]).max(1.);
    MediaViewport {
        width: w,
        height: h,
        dark_mode: false,
        reduced_motion: false,
    }
}

fn matches_complex(
    nodes: &[Element],
    parents: &[Option<usize>],
    prev_sib: &[Option<usize>],
    id: usize,
    sel: &ComplexSelector,
    work: &mut usize,
) -> bool {
    if sel.pseudo_element.is_some() || sel.parts.is_empty() {
        return false;
    }
    matches_from(
        nodes,
        parents,
        prev_sib,
        id,
        &sel.parts,
        &sel.combinators,
        sel.parts.len() - 1,
        0,
        work,
    )
}

#[allow(clippy::too_many_arguments)]
fn matches_from(
    nodes: &[Element],
    parents: &[Option<usize>],
    prev_sib: &[Option<usize>],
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
    if !matches_compound(nodes, parents, prev_sib, id, &parts[idx], depth, work) {
        return false;
    }
    if idx == 0 {
        return true;
    }
    match combinators[idx - 1] {
        Combinator::Child => parents[id].is_some_and(|p| {
            matches_from(nodes, parents, prev_sib, p, parts, combinators, idx - 1, depth + 1, work)
        }),
        Combinator::Descendant => {
            let mut anc = parents[id];
            while let Some(p) = anc {
                if *work == 0 {
                    return false;
                }
                if matches_from(nodes, parents, prev_sib, p, parts, combinators, idx - 1, depth + 1, work) {
                    return true;
                }
                anc = parents[p];
            }
            false
        }
        Combinator::NextSibling => prev_sib[id].is_some_and(|s| {
            matches_from(nodes, parents, prev_sib, s, parts, combinators, idx - 1, depth + 1, work)
        }),
        Combinator::SubsequentSibling => {
            let mut sib = prev_sib[id];
            while let Some(s) = sib {
                if *work == 0 {
                    return false;
                }
                if matches_from(nodes, parents, prev_sib, s, parts, combinators, idx - 1, depth + 1, work) {
                    return true;
                }
                sib = prev_sib[s];
            }
            false
        }
    }
}

fn matches_compound(
    nodes: &[Element],
    parents: &[Option<usize>],
    prev_sib: &[Option<usize>],
    id: usize,
    comp: &CompoundSelector,
    depth: usize,
    work: &mut usize,
) -> bool {
    if *work == 0 {
        return false;
    }
    *work -= 1;
    let el = &nodes[id];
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
        let Some(class_attr) = get_attr(&el.attrs, "class") else {
            return false;
        };
        for want_cls in &comp.classes {
            if !class_attr.split_ascii_whitespace().any(|c| c == want_cls) {
                return false;
            }
        }
    }
    for attr in &comp.attrs {
        if !matches_attr(&el.attrs, attr) {
            return false;
        }
    }
    for pseudo in &comp.pseudos {
        if !matches_pseudo(nodes, parents, prev_sib, id, pseudo, depth, work) {
            return false;
        }
    }
    true
}

fn matches_attr(attrs: &[(String, String)], matcher: &AttrMatcher) -> bool {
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
        AttrOp::Equals => eq(actual, &matcher.value),
        AttrOp::Includes => {
            !matcher.value.is_empty()
                && actual.split_ascii_whitespace().any(|tok| eq(tok, &matcher.value))
        }
        AttrOp::DashMatch => {
            eq(actual, &matcher.value)
                || (actual.len() > matcher.value.len()
                    && actual.as_bytes()[matcher.value.len()] == b'-'
                    && eq(&actual[..matcher.value.len()], &matcher.value))
        }
        AttrOp::Prefix => {
            !matcher.value.is_empty()
                && actual.len() >= matcher.value.len()
                && actual.is_char_boundary(matcher.value.len())
                && eq(&actual[..matcher.value.len()], &matcher.value)
        }
        AttrOp::Suffix => {
            !matcher.value.is_empty()
                && actual.len() >= matcher.value.len()
                && actual.is_char_boundary(actual.len() - matcher.value.len())
                && eq(&actual[actual.len() - matcher.value.len()..], &matcher.value)
        }
        AttrOp::Substring => {
            if matcher.value.is_empty() {
                false
            } else if matcher.case_insensitive {
                actual
                    .to_ascii_lowercase()
                    .contains(&matcher.value.to_ascii_lowercase())
            } else {
                actual.contains(&matcher.value)
            }
        }
    }
}

fn next_elem_sibling(nodes: &[Element], parents: &[Option<usize>], id: usize) -> Option<usize> {
    let parent = parents[id]?;
    let end = nodes[parent].end;
    let mut next = nodes[id].end;
    while next < end {
        if nodes[next].name != "#text" {
            return Some(next);
        }
        next = nodes[next].end;
    }
    None
}

fn nth_matches(a: i32, b: i32, index_1based: i32) -> bool {
    if a == 0 {
        index_1based == b
    } else {
        let diff = index_1based - b;
        diff % a == 0 && diff / a >= 0
    }
}

fn sibling_index(
    nodes: &[Element],
    parents: &[Option<usize>],
    id: usize,
    same_type: bool,
    from_end: bool,
) -> Option<i32> {
    let parent = parents[id]?;
    let target_name = nodes[id].name.as_str();
    let end = nodes[parent].end;
    let mut cur = parent + 1;
    let mut before = 0i32;
    let mut after = 0i32;
    let mut seen_self = false;
    while cur < end {
        let node = &nodes[cur];
        if node.name != "#text" && (!same_type || node.name == target_name) {
            if cur == id {
                seen_self = true;
            } else if seen_self {
                after += 1;
            } else {
                before += 1;
            }
        }
        cur = node.end;
    }
    if !seen_self {
        return None;
    }
    Some(if from_end { after + 1 } else { before + 1 })
}

fn matches_pseudo(
    nodes: &[Element],
    parents: &[Option<usize>],
    prev_sib: &[Option<usize>],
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
        PseudoClass::FirstChild => parents[id].is_some() && prev_sib[id].is_none(),
        PseudoClass::LastChild => {
            parents[id].is_some() && next_elem_sibling(nodes, parents, id).is_none()
        }
        PseudoClass::OnlyChild => {
            parents[id].is_some()
                && prev_sib[id].is_none()
                && next_elem_sibling(nodes, parents, id).is_none()
        }
        PseudoClass::FirstOfType => sibling_index(nodes, parents, id, true, false) == Some(1),
        PseudoClass::LastOfType => sibling_index(nodes, parents, id, true, true) == Some(1),
        PseudoClass::OnlyOfType => {
            sibling_index(nodes, parents, id, true, false) == Some(1)
                && sibling_index(nodes, parents, id, true, true) == Some(1)
        }
        PseudoClass::NthChild(a, b) => {
            sibling_index(nodes, parents, id, false, false).is_some_and(|n| nth_matches(*a, *b, n))
        }
        PseudoClass::NthLastChild(a, b) => {
            sibling_index(nodes, parents, id, false, true).is_some_and(|n| nth_matches(*a, *b, n))
        }
        PseudoClass::NthOfType(a, b) => {
            sibling_index(nodes, parents, id, true, false).is_some_and(|n| nth_matches(*a, *b, n))
        }
        PseudoClass::NthLastOfType(a, b) => {
            sibling_index(nodes, parents, id, true, true).is_some_and(|n| nth_matches(*a, *b, n))
        }
        PseudoClass::Empty => {
            let mut cur = id + 1;
            let end = nodes[id].end;
            while cur < end {
                if nodes[cur].name != "#text" || !nodes[cur].text.is_empty() {
                    return false;
                }
                cur = nodes[cur].end;
            }
            true
        }
        PseudoClass::Not(list) => !list
            .iter()
            .any(|s| matches_complex(nodes, parents, prev_sib, id, s, work)),
        PseudoClass::Is(list) | PseudoClass::Where(list) => list
            .iter()
            .any(|s| matches_complex(nodes, parents, prev_sib, id, s, work)),
        _ => false,
    }
}
