//! CSSOM Property-Value Grammar Validation, Canonicalization, and CSS Display Level 3 Parsing.
//!
//! Validates declaration values at parse time so invalid syntax is cleanly dropped in
//! stylesheets, `el.style.setProperty`, `el.style.<prop> = ...`, `CSS.supports()`, and `@supports`.

use crate::style::Display;
use crate::values::split_top_level_spaces;

impl Display {
    /// Parses a CSS Display Level 3 value (single-keyword legacy/box/internal values or
    /// multi-keyword `<display-outside> || <display-inside>` / `<display-listitem>`).
    /// Returns `None` for invalid combinations or unsupported values (e.g. `run-in`).
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut iter = trimmed.split_ascii_whitespace();
        let t1 = iter.next()?;
        let t2 = iter.next();
        let t3 = iter.next();
        if iter.next().is_some() {
            return None;
        }

        // Single-token fast path (handles legacy/box/internal values that cannot combine).
        if t2.is_none() {
            return match t1.to_ascii_lowercase().as_str() {
                "none" => Some(Self::None),
                "contents" => Some(Self::Contents),
                "block" | "flow" => Some(Self::Block),
                "inline" => Some(Self::Inline),
                "inline-block" => Some(Self::InlineBlock),
                "flow-root" => Some(Self::FlowRoot),
                "list-item" => Some(Self::ListItem),
                "flex" | "-webkit-box" | "-webkit-flex" => Some(Self::Flex),
                "inline-flex" | "-webkit-inline-flex" | "-webkit-inline-box" => {
                    Some(Self::InlineFlex)
                }
                "grid" => Some(Self::Grid),
                "inline-grid" => Some(Self::InlineGrid),
                "table" => Some(Self::Table),
                "inline-table" => Some(Self::InlineTable),
                "table-row-group" => Some(Self::TableRowGroup),
                "table-header-group" => Some(Self::TableHeaderGroup),
                "table-footer-group" => Some(Self::TableFooterGroup),
                "table-row" => Some(Self::TableRow),
                "table-column-group" => Some(Self::TableColumnGroup),
                "table-column" => Some(Self::TableColumn),
                "table-cell" => Some(Self::TableCell),
                "table-caption" => Some(Self::TableCaption),
                "ruby" => Some(Self::Ruby),
                "ruby-base" => Some(Self::RubyBase),
                "ruby-text" => Some(Self::RubyText),
                "math" => Some(Self::Math),
                _ => None,
            };
        }

        // Multi-keyword CSS Display 3 grammar:
        //   <display-outside> || <display-inside>
        //   <display-outside>? && [ flow | flow-root ]? && list-item
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Outside {
            Block,
            Inline,
        }
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Inside {
            Flow,
            FlowRoot,
            Table,
            Flex,
            Grid,
            Ruby,
            Math,
        }

        let mut outside: Option<Outside> = None;
        let mut inside: Option<Inside> = None;
        let mut list_item = false;

        for tok in [Some(t1), t2, t3].into_iter().flatten() {
            match tok.to_ascii_lowercase().as_str() {
                "block" => {
                    if outside.replace(Outside::Block).is_some() {
                        return None;
                    }
                }
                "inline" => {
                    if outside.replace(Outside::Inline).is_some() {
                        return None;
                    }
                }
                "flow" => {
                    if inside.replace(Inside::Flow).is_some() {
                        return None;
                    }
                }
                "flow-root" => {
                    if inside.replace(Inside::FlowRoot).is_some() {
                        return None;
                    }
                }
                "table" => {
                    if inside.replace(Inside::Table).is_some() {
                        return None;
                    }
                }
                "flex" => {
                    if inside.replace(Inside::Flex).is_some() {
                        return None;
                    }
                }
                "grid" => {
                    if inside.replace(Inside::Grid).is_some() {
                        return None;
                    }
                }
                "ruby" => {
                    if inside.replace(Inside::Ruby).is_some() {
                        return None;
                    }
                }
                "math" => {
                    if inside.replace(Inside::Math).is_some() {
                        return None;
                    }
                }
                "list-item" => {
                    if list_item {
                        return None;
                    }
                    list_item = true;
                }
                _ => return None,
            }
        }

        if list_item {
            let out = outside.unwrap_or(Outside::Block);
            let ins = inside.unwrap_or(Inside::Flow);
            return match (out, ins) {
                (Outside::Block, Inside::Flow) => Some(Self::ListItem),
                (Outside::Block, Inside::FlowRoot) => Some(Self::FlowRootListItem),
                (Outside::Inline, Inside::Flow) => Some(Self::InlineListItem),
                (Outside::Inline, Inside::FlowRoot) => Some(Self::InlineFlowRootListItem),
                _ => None,
            };
        }

        let ins = inside.unwrap_or(Inside::Flow);
        let out = outside.unwrap_or(match ins {
            Inside::Ruby | Inside::Math => Outside::Inline,
            _ => Outside::Block,
        });
        Some(match (out, ins) {
            (Outside::Block, Inside::Flow) => Self::Block,
            (Outside::Block, Inside::FlowRoot) => Self::FlowRoot,
            (Outside::Block, Inside::Flex) => Self::Flex,
            (Outside::Block, Inside::Grid) => Self::Grid,
            (Outside::Block, Inside::Table) => Self::Table,
            (Outside::Block, Inside::Ruby) => Self::BlockRuby,
            (Outside::Block, Inside::Math) => Self::BlockMath,
            (Outside::Inline, Inside::Flow) => Self::Inline,
            (Outside::Inline, Inside::FlowRoot) => Self::InlineBlock,
            (Outside::Inline, Inside::Flex) => Self::InlineFlex,
            (Outside::Inline, Inside::Grid) => Self::InlineGrid,
            (Outside::Inline, Inside::Table) => Self::InlineTable,
            (Outside::Inline, Inside::Ruby) => Self::Ruby,
            (Outside::Inline, Inside::Math) => Self::Math,
        })
    }

    /// Canonical CSS Display Level 3 serialization (both specified and computed).
    pub const fn css_text(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Inline => "inline",
            Self::InlineBlock => "inline-block",
            Self::FlowRoot => "flow-root",
            Self::ListItem => "list-item",
            Self::InlineListItem => "inline list-item",
            Self::FlowRootListItem => "flow-root list-item",
            Self::InlineFlowRootListItem => "inline flow-root list-item",
            Self::Flex => "flex",
            Self::InlineFlex => "inline-flex",
            Self::Grid => "grid",
            Self::InlineGrid => "inline-grid",
            Self::Table => "table",
            Self::InlineTable => "inline-table",
            Self::TableRowGroup => "table-row-group",
            Self::TableHeaderGroup => "table-header-group",
            Self::TableFooterGroup => "table-footer-group",
            Self::TableRow => "table-row",
            Self::TableColumnGroup => "table-column-group",
            Self::TableColumn => "table-column",
            Self::TableCell => "table-cell",
            Self::TableCaption => "table-caption",
            Self::Math => "math",
            Self::BlockMath => "block math",
            Self::Ruby => "ruby",
            Self::BlockRuby => "block ruby",
            Self::RubyBase => "ruby-base",
            Self::RubyText => "ruby-text",
            Self::Contents => "contents",
            Self::None => "none",
        }
    }

    /// CSS Display Level 3 §2.7 / CSS 2.1 §9.7 blockification (for floats, abspos,
    /// flex/grid items, fullscreen, etc.). Does NOT alter `none` or `contents`
    /// (root `contents` is handled separately).
    pub const fn blockify(self) -> Self {
        match self {
            Self::Inline
            | Self::InlineBlock
            | Self::TableRowGroup
            | Self::TableHeaderGroup
            | Self::TableFooterGroup
            | Self::TableRow
            | Self::TableColumnGroup
            | Self::TableColumn
            | Self::TableCell
            | Self::TableCaption
            | Self::RubyBase
            | Self::RubyText => Self::Block,
            Self::InlineTable => Self::Table,
            Self::InlineFlex => Self::Flex,
            Self::InlineGrid => Self::Grid,
            Self::InlineListItem => Self::ListItem,
            Self::InlineFlowRootListItem => Self::FlowRootListItem,
            Self::Ruby => Self::BlockRuby,
            Self::Math => Self::BlockMath,
            other => other,
        }
    }

    /// CSS Display Level 3 §2.7 / CSS Ruby 1 §2.2 inlinification (for descendants of ruby).
    pub const fn inlinify(self) -> Self {
        match self {
            Self::Block | Self::FlowRoot => Self::InlineBlock,
            Self::Flex => Self::InlineFlex,
            Self::Grid => Self::InlineGrid,
            Self::Table => Self::InlineTable,
            Self::ListItem => Self::InlineListItem,
            Self::FlowRootListItem => Self::InlineFlowRootListItem,
            Self::BlockRuby => Self::Ruby,
            Self::BlockMath => Self::Math,
            other => other,
        }
    }

    /// True if the outer display type is inline-level.
    pub const fn is_inline_outside(self) -> bool {
        matches!(
            self,
            Self::Inline
                | Self::InlineBlock
                | Self::InlineFlex
                | Self::InlineGrid
                | Self::InlineTable
                | Self::InlineListItem
                | Self::InlineFlowRootListItem
                | Self::Ruby
                | Self::Math
        )
    }

    /// True if the outer display type is block-level.
    pub const fn is_block_outside(self) -> bool {
        matches!(
            self,
            Self::Block
                | Self::FlowRoot
                | Self::ListItem
                | Self::FlowRootListItem
                | Self::Flex
                | Self::Grid
                | Self::Table
                | Self::BlockRuby
                | Self::BlockMath
        )
    }

    /// True if this display creates an atomic inline-level box.
    pub const fn is_atomic_inline(self) -> bool {
        matches!(
            self,
            Self::InlineBlock
                | Self::InlineFlex
                | Self::InlineGrid
                | Self::InlineTable
                | Self::InlineFlowRootListItem
        )
    }

    pub const fn is_table(self) -> bool {
        matches!(self, Self::Table | Self::InlineTable)
    }

    pub const fn is_table_row_group(self) -> bool {
        matches!(
            self,
            Self::TableRowGroup | Self::TableHeaderGroup | Self::TableFooterGroup
        )
    }

    pub const fn is_table_internal(self) -> bool {
        matches!(
            self,
            Self::TableRowGroup
                | Self::TableHeaderGroup
                | Self::TableFooterGroup
                | Self::TableRow
                | Self::TableColumnGroup
                | Self::TableColumn
                | Self::TableCell
                | Self::TableCaption
        )
    }

    pub const fn is_layout_internal(self) -> bool {
        self.is_table_internal() || matches!(self, Self::RubyBase | Self::RubyText)
    }

    pub const fn is_list_item(self) -> bool {
        matches!(
            self,
            Self::ListItem
                | Self::FlowRootListItem
                | Self::InlineListItem
                | Self::InlineFlowRootListItem
        )
    }

    pub const fn is_flow_root(self) -> bool {
        matches!(
            self,
            Self::FlowRoot | Self::FlowRootListItem | Self::InlineFlowRootListItem
        )
    }

    pub const fn establishes_bfc(self) -> bool {
        matches!(
            self,
            Self::FlowRoot
                | Self::FlowRootListItem
                | Self::InlineBlock
                | Self::InlineFlowRootListItem
                | Self::Table
                | Self::InlineTable
                | Self::TableCell
                | Self::TableCaption
                | Self::Flex
                | Self::InlineFlex
                | Self::Grid
                | Self::InlineGrid
        )
    }

    pub const fn is_ruby_container(self) -> bool {
        matches!(
            self,
            Self::Ruby | Self::BlockRuby | Self::RubyBase | Self::RubyText
        )
    }
}

pub(crate) fn is_css_wide_keyword(s: &str) -> bool {
    matches!(
        s.to_ascii_lowercase().as_str(),
        "initial" | "inherit" | "unset" | "revert" | "revert-layer"
    )
}

fn has_balanced_delimiters(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut stack: Vec<u8> = Vec::new();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'\\' if i + 1 < bytes.len() => {
                i += 2;
                continue;
            }
            b'(' => stack.push(b')'),
            b'[' => stack.push(b']'),
            b'{' => stack.push(b'}'),
            b')' | b']' | b'}' => {
                if stack.pop() != Some(b) {
                    return false;
                }
            }
            _ => {}
        }
        i += 1;
    }
    quote.is_none() && stack.is_empty()
}

fn contains_var_or_env(val: &str) -> bool {
    let lower = val.to_ascii_lowercase();
    lower.contains("var(--") || lower.contains("env(")
}

fn is_math_fn(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    (lower.starts_with("calc(")
        || lower.starts_with("min(")
        || lower.starts_with("max(")
        || lower.starts_with("clamp(")
        || lower.starts_with("round(")
        || lower.starts_with("abs(")
        || lower.starts_with("sign("))
        && lower.ends_with(')')
        && has_balanced_delimiters(tok)
}

fn is_valid_number(tok: &str) -> Option<f64> {
    if tok.is_empty() {
        return None;
    }
    // Reject NaN, inf, leading/trailing whitespace, underscores
    if !tok
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E'))
    {
        return None;
    }
    let v: f64 = tok.parse().ok()?;
    v.is_finite().then_some(v)
}

fn is_valid_integer(tok: &str) -> Option<i32> {
    if tok.is_empty() {
        return None;
    }
    let digits = tok
        .strip_prefix('+')
        .or_else(|| tok.strip_prefix('-'))
        .unwrap_or(tok);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    tok.parse::<i32>().ok()
}

/// Validates an integer/number-only math function like `calc(34.1)` or `calc(1 + 2)`.
fn is_unitless_math_fn(tok: &str) -> bool {
    if !is_math_fn(tok) {
        return false;
    }
    let Some(open) = tok.find('(') else {
        return false;
    };
    let inner = tok[open + 1..tok.len() - 1].trim();
    if inner.is_empty() {
        return false;
    }
    // Reject obvious unit suffixes like px, %, em, rem, vw, vh, deg, etc.
    let lower = inner.to_ascii_lowercase();
    if lower.contains('%') {
        return false;
    }
    for word in lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '.') {
        if word.is_empty() {
            continue;
        }
        if is_valid_number(word).is_some() {
            continue;
        }
        if matches!(
            word,
            "calc" | "min" | "max" | "clamp" | "round" | "abs" | "sign" | "pi" | "e"
                | "nearest" | "up" | "down" | "to" | "zero"
        ) {
            continue;
        }
        return false;
    }
    true
}

const LENGTH_UNITS: &[&str] = &[
    "px", "em", "rem", "ex", "rex", "cap", "rcap", "ch", "rch", "ic", "ric", "lh", "rlh",
    "vw", "vh", "vi", "vb", "vmin", "vmax", "svw", "svh", "svi", "svb", "svmin", "svmax",
    "lvw", "lvh", "lvi", "lvb", "lvmin", "lvmax", "dvw", "dvh", "dvi", "dvb", "dvmin", "dvmax",
    "cqw", "cqh", "cqi", "cqb", "cqmin", "cqmax", "cm", "mm", "q", "in", "pt", "pc",
];

fn parse_length_or_pct_value(tok: &str) -> Option<(f64, bool)> {
    if tok == "0" || tok == "+0" || tok == "-0" {
        return Some((0.0, false));
    }
    if let Some(num) = tok.strip_suffix('%') {
        return Some((is_valid_number(num)?, true));
    }
    let lower = tok.to_ascii_lowercase();
    for unit in LENGTH_UNITS {
        if let Some(num) = lower.strip_suffix(unit)
            && !num.is_empty()
        {
            return Some((is_valid_number(num)?, false));
        }
    }
    None
}

fn is_nonneg_length_or_pct(tok: &str) -> bool {
    if is_math_fn(tok) {
        return true;
    }
    parse_length_or_pct_value(tok).is_some_and(|(v, _)| v >= 0.0)
}

fn is_nonneg_flex_unit(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    lower
        .strip_suffix("fr")
        .and_then(is_valid_number)
        .is_some_and(|v| v >= 0.0)
}

fn is_valid_custom_ident(tok: &str) -> bool {
    if tok.is_empty() {
        return false;
    }
    let lower = tok.to_ascii_lowercase();
    if is_css_wide_keyword(&lower) || lower == "default" {
        return false;
    }
    let bytes = tok.as_bytes();
    let first = bytes[0];
    if first.is_ascii_digit() {
        return false;
    }
    if first == b'-' && bytes.get(1).is_some_and(|b| b.is_ascii_digit() || *b == b'-') {
        return false;
    }
    tok.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '\\') || !c.is_ascii()
    })
}

fn is_valid_grid_line(segment: &str) -> bool {
    let toks = split_top_level_spaces(segment);
    if toks.is_empty() || toks.len() > 3 {
        return false;
    }
    if toks.len() == 1 {
        let t = toks[0];
        if t.eq_ignore_ascii_case("auto") {
            return true;
        }
        if let Some(n) = is_valid_integer(t) {
            return n != 0;
        }
        if is_unitless_math_fn(t) {
            return true;
        }
        return !t.eq_ignore_ascii_case("span") && is_valid_custom_ident(t);
    }
    let has_span = toks.iter().any(|t| t.eq_ignore_ascii_case("span"));
    if has_span {
        if toks.iter().filter(|t| t.eq_ignore_ascii_case("span")).count() != 1 {
            return false;
        }
        let mut has_int = false;
        let mut has_ident = false;
        for t in toks {
            if t.eq_ignore_ascii_case("span") {
                continue;
            }
            if let Some(n) = is_valid_integer(t) {
                if n <= 0 || has_int {
                    return false;
                }
                has_int = true;
            } else if is_unitless_math_fn(t) {
                if has_int {
                    return false;
                }
                has_int = true;
            } else if !t.eq_ignore_ascii_case("auto") && is_valid_custom_ident(t) {
                if has_ident {
                    return false;
                }
                has_ident = true;
            } else {
                return false;
            }
        }
        return has_int || has_ident;
    }
    // `<integer != 0> && <custom-ident>` (2 tokens)
    if toks.len() != 2 {
        return false;
    }
    let is_int = |t: &str| is_valid_integer(t).is_some_and(|n| n != 0) || is_unitless_math_fn(t);
    let is_id = |t: &str| {
        !t.eq_ignore_ascii_case("auto")
            && !t.eq_ignore_ascii_case("span")
            && is_valid_custom_ident(t)
    };
    (is_int(toks[0]) && is_id(toks[1])) || (is_id(toks[0]) && is_int(toks[1]))
}

fn validate_grid_shorthand(val: &str, max_parts: usize) -> Option<String> {
    let parts: Vec<&str> = val.split('/').map(str::trim).collect();
    if parts.is_empty() || parts.len() > max_parts {
        return None;
    }
    for part in &parts {
        if !is_valid_grid_line(part) {
            return None;
        }
    }
    Some(val.trim().to_owned())
}

fn is_valid_track_breadth(tok: &str, allow_flex: bool) -> bool {
    let lower = tok.to_ascii_lowercase();
    matches!(lower.as_str(), "auto" | "min-content" | "max-content")
        || is_nonneg_length_or_pct(tok)
        || (allow_flex && is_nonneg_flex_unit(tok))
}

fn is_valid_track_size(tok: &str) -> bool {
    if is_valid_track_breadth(tok, true) {
        return true;
    }
    let lower = tok.to_ascii_lowercase();
    if lower.starts_with("minmax(") && tok.ends_with(')') {
        let inner = &tok[7..tok.len() - 1];
        let parts = crate::values::split_top_level_commas(inner);
        return parts.len() == 2
            && is_valid_track_breadth(parts[0].trim(), false)
            && is_valid_track_breadth(parts[1].trim(), true);
    }
    if lower.starts_with("fit-content(") && tok.ends_with(')') {
        let inner = &tok[12..tok.len() - 1];
        return is_nonneg_length_or_pct(inner.trim());
    }
    false
}

fn is_valid_line_names(tok: &str) -> bool {
    let Some(inner) = tok.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return false;
    };
    inner.split_ascii_whitespace().all(|id| {
        !id.eq_ignore_ascii_case("span")
            && !id.eq_ignore_ascii_case("auto")
            && is_valid_custom_ident(id)
    })
}

fn validate_track_list(val: &str, allow_repeat: bool) -> bool {
    let toks = split_top_level_spaces(val);
    if toks.is_empty() {
        return false;
    }
    let mut prev_was_names = false;
    let mut has_track = false;
    for tok in toks {
        if tok.starts_with('[') {
            if prev_was_names || !is_valid_line_names(tok) {
                return false;
            }
            prev_was_names = true;
            continue;
        }
        prev_was_names = false;
        if allow_repeat {
            let lower = tok.to_ascii_lowercase();
            if let Some(inner) = lower.strip_prefix("repeat(").and_then(|s| s.strip_suffix(')')) {
                let Some((count_str, tracks_str)) = inner.split_once(',') else {
                    return false;
                };
                let c = count_str.trim();
                let count_ok = matches!(c, "auto-fill" | "auto-fit")
                    || is_valid_integer(c).is_some_and(|n| n > 0);
                if !count_ok || !validate_track_list(tracks_str.trim(), false) {
                    return false;
                }
                has_track = true;
                continue;
            }
        }
        if !is_valid_track_size(tok) {
            return false;
        }
        has_track = true;
    }
    has_track
}

fn validate_grid_template_areas(val: &str) -> bool {
    if val.eq_ignore_ascii_case("none") {
        return true;
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    let bytes = val.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let q = bytes[i];
        if q != b'"' && q != b'\'' {
            return false;
        }
        i += 1;
        let start = i;
        while i < bytes.len() && bytes[i] != q {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
            } else {
                i += 1;
            }
        }
        if i >= bytes.len() {
            return false;
        }
        let content = &val[start..i];
        i += 1;
        let mut cells = Vec::new();
        for tok in content.split_ascii_whitespace() {
            if tok.bytes().all(|b| b == b'.') {
                cells.push(".".to_owned());
            } else if tok.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_') || !c.is_ascii()) {
                cells.push(tok.to_owned());
            } else {
                return false;
            }
        }
        if cells.is_empty() {
            return false;
        }
        rows.push(cells);
    }
    if rows.is_empty() {
        return false;
    }
    let cols = rows[0].len();
    if rows.iter().any(|r| r.len() != cols) {
        return false;
    }
    // Each named area must form a single axis-aligned rectangle.
    let mut bounds: std::collections::HashMap<&str, (usize, usize, usize, usize, usize)> =
        std::collections::HashMap::new();
    for (r, row) in rows.iter().enumerate() {
        for (c, cell) in row.iter().enumerate() {
            if cell == "." {
                continue;
            }
            let e = bounds.entry(cell.as_str()).or_insert((r, r, c, c, 0));
            e.0 = e.0.min(r);
            e.1 = e.1.max(r);
            e.2 = e.2.min(c);
            e.3 = e.3.max(c);
            e.4 += 1;
        }
    }
    bounds.values().all(|&(r0, r1, c0, c1, count)| {
        (r1 - r0 + 1) * (c1 - c0 + 1) == count
    })
}

fn validate_align_position(toks: &[&str], allow_left_right: bool, allow_self: bool) -> bool {
    match toks {
        [pos] => {
            let p = pos.to_ascii_lowercase();
            matches!(p.as_str(), "center" | "start" | "end" | "flex-start" | "flex-end")
                || (allow_self && matches!(p.as_str(), "self-start" | "self-end"))
                || (allow_left_right && matches!(p.as_str(), "left" | "right"))
        }
        [ov, pos] => {
            matches!(ov.to_ascii_lowercase().as_str(), "safe" | "unsafe")
                && validate_align_position(&[pos], allow_left_right, allow_self)
        }
        _ => false,
    }
}

fn validate_baseline(toks: &[&str]) -> bool {
    match toks {
        [b] => b.eq_ignore_ascii_case("baseline"),
        [q, b] => {
            matches!(q.to_ascii_lowercase().as_str(), "first" | "last")
                && b.eq_ignore_ascii_case("baseline")
        }
        _ => false,
    }
}

fn validate_content_dist(tok: &str) -> bool {
    matches!(
        tok.to_ascii_lowercase().as_str(),
        "space-between" | "space-around" | "space-evenly" | "stretch"
    )
}

fn validate_flex_shorthand(val: &str) -> Option<String> {
    let toks = split_top_level_spaces(val);
    if toks.is_empty() || toks.len() > 3 {
        return None;
    }
    if toks.len() == 1 && toks[0].eq_ignore_ascii_case("none") {
        return Some("none".to_owned());
    }
    let is_num = |t: &str| {
        is_valid_number(t).is_some_and(|v| v >= 0.0) || is_unitless_math_fn(t)
    };
    let is_basis = |t: &str| {
        let low = t.to_ascii_lowercase();
        matches!(
            low.as_str(),
            "auto" | "content" | "min-content" | "max-content" | "fit-content"
        ) || (t != "0" && is_nonneg_length_or_pct(t))
    };
    // Grammar: <flex-grow> <flex-shrink>? || <flex-basis>
    // Numbers must be contiguous (`flex: 1 10px 2` is invalid!).
    let mut i = 0;
    let mut saw_nums = false;
    let mut saw_basis = false;
    while i < toks.len() {
        let t = toks[i];
        if !saw_nums && is_num(t) {
            saw_nums = true;
            i += 1;
            if i < toks.len() && is_num(toks[i]) {
                i += 1;
            }
        } else if !saw_basis && (is_basis(t) || (saw_nums && t == "0")) {
            saw_basis = true;
            i += 1;
        } else {
            return None;
        }
    }
    Some(val.trim().to_owned())
}

/// Validates and canonicalizes a single CSS declaration value.
/// Returns `Some(canonical)` if valid, `None` if syntactically invalid for `property`.
pub fn validate_property_value(property: &str, raw_value: &str) -> Option<String> {
    let val = raw_value.trim();
    if val.is_empty() {
        return None;
    }
    if property.starts_with("--") {
        return has_balanced_delimiters(val).then(|| val.to_owned());
    }
    if !has_balanced_delimiters(val) {
        return None;
    }
    // CSS-wide keywords are valid on every standard property.
    if is_css_wide_keyword(val) {
        return Some(val.to_ascii_lowercase());
    }
    // Declarations containing `var(--...)` or `env(...)` are valid at parse time.
    if contains_var_or_env(val) {
        return Some(val.to_owned());
    }

    match property {
        "display" => {
            let low = val.to_ascii_lowercase();
            // Preserve legacy `-webkit-box` / `-webkit-inline-box` verbatim so `-webkit-line-clamp`
            // keeps recognizing the legacy box model in `style.rs`.
            if matches!(
                low.as_str(),
                "-webkit-box" | "-webkit-inline-box" | "-webkit-flex" | "-webkit-inline-flex"
            ) {
                return Some(low);
            }
            Display::parse(val).map(|d| d.css_text().to_owned())
        }
        "reading-flow" => {
            let low = val.to_ascii_lowercase();
            matches!(
                low.as_str(),
                "normal"
                    | "flex-visual"
                    | "flex-flow"
                    | "grid-rows"
                    | "grid-columns"
                    | "grid-order"
                    | "source-order"
            )
            .then_some(low)
        }
        "reading-order" => {
            if is_valid_integer(val).is_some() || is_unitless_math_fn(val) {
                Some(val.to_owned())
            } else {
                None
            }
        }
        "position" => {
            let low = val.to_ascii_lowercase();
            match low.as_str() {
                "static" | "relative" | "absolute" | "fixed" | "sticky" => Some(low),
                "-webkit-sticky" => Some("sticky".to_owned()),
                _ => None,
            }
        }
        "float" => {
            let low = val.to_ascii_lowercase();
            matches!(
                low.as_str(),
                "none" | "left" | "right" | "inline-start" | "inline-end"
            )
            .then_some(low)
        }
        "clear" => {
            let low = val.to_ascii_lowercase();
            matches!(
                low.as_str(),
                "none" | "left" | "right" | "both" | "inline-start" | "inline-end"
            )
            .then_some(low)
        }
        "box-sizing" => {
            let low = val.to_ascii_lowercase();
            matches!(low.as_str(), "content-box" | "border-box").then_some(low)
        }
        "visibility" => {
            let low = val.to_ascii_lowercase();
            matches!(low.as_str(), "visible" | "hidden" | "collapse").then_some(low)
        }
        "overflow-x" | "overflow-y" | "overflow-inline" | "overflow-block" => {
            let low = val.to_ascii_lowercase();
            matches!(
                low.as_str(),
                "visible" | "hidden" | "clip" | "scroll" | "auto" | "overlay"
            )
            .then_some(low)
        }
        "overflow" => {
            let toks: Vec<&str> = val.split_ascii_whitespace().collect();
            let valid = |t: &str| {
                matches!(
                    t.to_ascii_lowercase().as_str(),
                    "visible" | "hidden" | "clip" | "scroll" | "auto" | "overlay"
                )
            };
            match toks.as_slice() {
                [a] if valid(a) => Some(a.to_ascii_lowercase()),
                [a, b] if valid(a) && valid(b) => {
                    let al = a.to_ascii_lowercase();
                    let bl = b.to_ascii_lowercase();
                    if al == bl {
                        Some(al)
                    } else {
                        Some(format!("{al} {bl}"))
                    }
                }
                _ => None,
            }
        }
        "text-align" => {
            let low = val.to_ascii_lowercase();
            matches!(
                low.as_str(),
                "start"
                    | "end"
                    | "left"
                    | "right"
                    | "center"
                    | "justify"
                    | "match-parent"
                    | "-webkit-center"
                    | "-webkit-left"
                    | "-webkit-right"
                    | "-webkit-match-parent"
                    | "-moz-center"
                    | "-moz-left"
                    | "-moz-right"
            )
            .then_some(low)
        }
        "flex-direction" | "-webkit-flex-direction" => {
            let low = val.to_ascii_lowercase();
            matches!(
                low.as_str(),
                "row" | "row-reverse" | "column" | "column-reverse"
            )
            .then_some(low)
        }
        "flex-wrap" | "-webkit-flex-wrap" => {
            let low = val.to_ascii_lowercase();
            matches!(low.as_str(), "nowrap" | "wrap" | "wrap-reverse").then_some(low)
        }
        "flex-flow" | "-webkit-flex-flow" => {
            let toks: Vec<&str> = val.split_ascii_whitespace().collect();
            if toks.is_empty() || toks.len() > 2 {
                return None;
            }
            let mut dir: Option<String> = None;
            let mut wrap: Option<String> = None;
            for t in toks {
                let low = t.to_ascii_lowercase();
                if matches!(
                    low.as_str(),
                    "row" | "row-reverse" | "column" | "column-reverse"
                ) {
                    if dir.replace(low).is_some() {
                        return None;
                    }
                } else if matches!(low.as_str(), "nowrap" | "wrap" | "wrap-reverse") {
                    if wrap.replace(low).is_some() {
                        return None;
                    }
                } else {
                    return None;
                }
            }
            match (dir, wrap) {
                (Some(d), Some(w)) => Some(format!("{d} {w}")),
                (Some(d), None) => Some(d),
                (None, Some(w)) => Some(w),
                (None, None) => None,
            }
        }
        "flex-grow" | "-webkit-flex-grow" | "flex-shrink" | "-webkit-flex-shrink" => {
            if is_valid_number(val).is_some_and(|v| v >= 0.0) || is_unitless_math_fn(val) {
                Some(val.to_owned())
            } else {
                None
            }
        }
        "flex-basis" | "-webkit-flex-basis" => {
            let low = val.to_ascii_lowercase();
            if matches!(
                low.as_str(),
                "auto" | "content" | "min-content" | "max-content" | "fit-content"
            ) {
                Some(low)
            } else if is_nonneg_length_or_pct(val) {
                Some(val.to_owned())
            } else {
                None
            }
        }
        "flex" | "-webkit-flex" => validate_flex_shorthand(val),
        "order" | "-webkit-order" => {
            if is_valid_integer(val).is_some() || is_unitless_math_fn(val) {
                Some(val.to_owned())
            } else {
                None
            }
        }
        "align-items" | "-webkit-align-items" => {
            let toks: Vec<&str> = val.split_ascii_whitespace().collect();
            let ok = match toks.as_slice() {
                [k] if matches!(
                    k.to_ascii_lowercase().as_str(),
                    "normal" | "stretch" | "anchor-center"
                ) =>
                {
                    true
                }
                _ => validate_baseline(&toks) || validate_align_position(&toks, false, true),
            };
            ok.then(|| val.to_ascii_lowercase())
        }
        "align-self" | "-webkit-align-self" => {
            let toks: Vec<&str> = val.split_ascii_whitespace().collect();
            let ok = match toks.as_slice() {
                [k] if matches!(
                    k.to_ascii_lowercase().as_str(),
                    "auto" | "normal" | "stretch" | "anchor-center"
                ) =>
                {
                    true
                }
                _ => validate_baseline(&toks) || validate_align_position(&toks, false, true),
            };
            ok.then(|| val.to_ascii_lowercase())
        }
        "justify-items" => {
            let toks: Vec<&str> = val.split_ascii_whitespace().collect();
            let ok = match toks.as_slice() {
                [k] if matches!(
                    k.to_ascii_lowercase().as_str(),
                    "normal" | "stretch" | "legacy" | "anchor-center"
                ) =>
                {
                    true
                }
                [a, b]
                    if a.eq_ignore_ascii_case("legacy")
                        && matches!(b.to_ascii_lowercase().as_str(), "left" | "right" | "center") =>
                {
                    true
                }
                [a, b]
                    if b.eq_ignore_ascii_case("legacy")
                        && matches!(a.to_ascii_lowercase().as_str(), "left" | "right" | "center") =>
                {
                    true
                }
                _ => validate_baseline(&toks) || validate_align_position(&toks, true, true),
            };
            ok.then(|| val.to_ascii_lowercase())
        }
        "justify-self" => {
            let toks: Vec<&str> = val.split_ascii_whitespace().collect();
            let ok = match toks.as_slice() {
                [k] if matches!(
                    k.to_ascii_lowercase().as_str(),
                    "auto" | "normal" | "stretch" | "anchor-center"
                ) =>
                {
                    true
                }
                _ => validate_baseline(&toks) || validate_align_position(&toks, true, true),
            };
            ok.then(|| val.to_ascii_lowercase())
        }
        "justify-content" | "-webkit-justify-content" => {
            let toks: Vec<&str> = val.split_ascii_whitespace().collect();
            let ok = match toks.as_slice() {
                [k] if k.eq_ignore_ascii_case("normal") || validate_content_dist(k) => true,
                _ => validate_align_position(&toks, true, false),
            };
            ok.then(|| val.to_ascii_lowercase())
        }
        "align-content" | "-webkit-align-content" => {
            let toks: Vec<&str> = val.split_ascii_whitespace().collect();
            let ok = match toks.as_slice() {
                [k] if k.eq_ignore_ascii_case("normal") || validate_content_dist(k) => true,
                _ => validate_baseline(&toks) || validate_align_position(&toks, false, false),
            };
            ok.then(|| val.to_ascii_lowercase())
        }
        "grid-auto-flow" => {
            let toks: Vec<&str> = val.split_ascii_whitespace().collect();
            let mut axis: Option<&str> = None;
            let mut dense = false;
            if toks.is_empty() || toks.len() > 2 {
                return None;
            }
            for t in toks {
                match t.to_ascii_lowercase().as_str() {
                    "row" => {
                        if axis.replace("row").is_some() {
                            return None;
                        }
                    }
                    "column" => {
                        if axis.replace("column").is_some() {
                            return None;
                        }
                    }
                    "dense" => {
                        if dense {
                            return None;
                        }
                        dense = true;
                    }
                    _ => return None,
                }
            }
            match (axis, dense) {
                (Some("column"), true) => Some("column dense".to_owned()),
                (Some("column"), false) => Some("column".to_owned()),
                (Some("row") | None, true) => Some("dense".to_owned()),
                (Some("row"), false) => Some("row".to_owned()),
                _ => None,
            }
        }
        "grid-row-start" | "grid-row-end" | "grid-column-start" | "grid-column-end" => {
            is_valid_grid_line(val).then(|| val.to_owned())
        }
        "grid-row" | "grid-column" => validate_grid_shorthand(val, 2),
        "grid-area" => validate_grid_shorthand(val, 4),
        "grid-auto-columns" | "grid-auto-rows" => {
            let toks = split_top_level_spaces(val);
            (!toks.is_empty() && toks.iter().all(|t| is_valid_track_size(t)))
                .then(|| val.to_owned())
        }
        "grid-template-columns" | "grid-template-rows" => {
            let low = val.to_ascii_lowercase();
            if low == "none" {
                Some("none".to_owned())
            } else if low == "subgrid" || low.starts_with("subgrid ") {
                Some(val.to_owned())
            } else if validate_track_list(val, true) {
                Some(val.to_owned())
            } else {
                None
            }
        }
        "grid-template-areas" => {
            validate_grid_template_areas(val).then(|| val.to_owned())
        }
        // Properties whose full grammar isn't yet restricted here pass through unchanged.
        _ => Some(val.to_owned()),
    }
}

/// Evaluates an `@supports` condition string (supports `not`, `and`, `or`, parentheses,
/// `(property: value)` declarations, and `selector(...)`).
pub fn eval_supports_condition(cond: &str) -> bool {
    let s = cond.trim();
    if s.is_empty() {
        return false;
    }
    // Strip redundant outer parentheses if they wrap the entire expression.
    let s = strip_wrapping_parens(s);

    // Split top-level `or` / `and` (CSS Conditional Rules 3 disallows mixing at same level,
    // but handling `or` then `and` gracefully covers valid expressions).
    if let Some(parts) = split_top_level_combinator(s, "or") {
        return parts.into_iter().any(eval_supports_condition);
    }
    if let Some(parts) = split_top_level_combinator(s, "and") {
        return parts.into_iter().all(eval_supports_condition);
    }
    let lower = s.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("not")
        && rest.starts_with(|c: char| c.is_ascii_whitespace() || c == '(')
    {
        return !eval_supports_condition(&s[3..]);
    }
    if let Some(inner) = lower
        .strip_prefix("selector(")
        .and_then(|r| r.strip_suffix(')'))
    {
        let raw_inner = &s[9..s.len() - 1];
        let _ = inner;
        return crate::selector::parse_selector_list(raw_inner).is_ok();
    }
    // Declaration `(property: value)`
    if let Some((prop, val)) = s.split_once(':') {
        let p = prop.trim().to_ascii_lowercase();
        let v = val.trim();
        let v = if let Some(idx) = v.rfind('!')
            && v[idx + 1..].trim().eq_ignore_ascii_case("important")
        {
            v[..idx].trim()
        } else {
            v
        };
        if p.is_empty() || v.is_empty() {
            return false;
        }
        // Reject known unsupported drafts so `@supports (display-visibility: ...)` is false.
        if p == "display-visibility" || p == "reading-flow-grid-lanes" {
            return false;
        }
        return validate_property_value(&p, v).is_some();
    }
    false
}

fn strip_wrapping_parens(mut s: &str) -> &str {
    loop {
        s = s.trim();
        if !(s.starts_with('(') && s.ends_with(')')) {
            return s;
        }
        let bytes = s.as_bytes();
        let mut depth = 0i32;
        let mut quote: Option<u8> = None;
        let mut wraps_all = true;
        for (i, &b) in bytes.iter().enumerate() {
            if let Some(q) = quote {
                if b == q && (i == 0 || bytes[i - 1] != b'\\') {
                    quote = None;
                }
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 && i + 1 < bytes.len() {
                        wraps_all = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if wraps_all && depth == 0 {
            s = &s[1..s.len() - 1];
        } else {
            return s;
        }
    }
}

fn split_top_level_combinator<'a>(s: &'a str, kw: &str) -> Option<Vec<&'a str>> {
    let bytes = s.as_bytes();
    let kw_len = kw.len();
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' | b'[' => depth += 1,
            b')' | b']' => depth = (depth - 1).max(0),
            _ if depth == 0 && i + kw_len <= bytes.len() => {
                if bytes[i..i + kw_len].eq_ignore_ascii_case(kw.as_bytes()) {
                    let before_ok = i > 0
                        && (bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b')');
                    let after_ok = i + kw_len < bytes.len()
                        && (bytes[i + kw_len].is_ascii_whitespace() || bytes[i + kw_len] == b'(');
                    if before_ok && after_ok {
                        parts.push(s[start..i].trim());
                        start = i + kw_len;
                        i += kw_len;
                        continue;
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    if parts.is_empty() {
        None
    } else {
        parts.push(s[start..].trim());
        Some(parts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_display_3_parse_and_canonical_serialization() {
        let cases = [
            ("block flow", Display::Block, "block"),
            ("flow block", Display::Block, "block"),
            ("inline flow", Display::Inline, "inline"),
            ("flow", Display::Block, "block"),
            ("flow-root", Display::FlowRoot, "flow-root"),
            ("block flow-root", Display::FlowRoot, "flow-root"),
            ("inline flow-root", Display::InlineBlock, "inline-block"),
            ("flow-root inline", Display::InlineBlock, "inline-block"),
            ("block flex", Display::Flex, "flex"),
            ("inline flex", Display::InlineFlex, "inline-flex"),
            ("block grid", Display::Grid, "grid"),
            ("inline grid", Display::InlineGrid, "inline-grid"),
            ("block table", Display::Table, "table"),
            ("inline table", Display::InlineTable, "inline-table"),
            ("inline list-item", Display::InlineListItem, "inline list-item"),
            ("flow-root list-item", Display::FlowRootListItem, "flow-root list-item"),
            (
                "inline flow-root list-item",
                Display::InlineFlowRootListItem,
                "inline flow-root list-item",
            ),
            ("block flow list-item", Display::ListItem, "list-item"),
            ("math", Display::Math, "math"),
            ("inline math", Display::Math, "math"),
            ("block math", Display::BlockMath, "block math"),
            ("ruby", Display::Ruby, "ruby"),
            ("block ruby", Display::BlockRuby, "block ruby"),
            ("table-header-group", Display::TableHeaderGroup, "table-header-group"),
            ("table-footer-group", Display::TableFooterGroup, "table-footer-group"),
            ("contents", Display::Contents, "contents"),
            ("none", Display::None, "none"),
        ];
        for (raw, expected, canonical) in cases {
            assert_eq!(Display::parse(raw), Some(expected), "parse({raw:?})");
            assert_eq!(expected.css_text(), canonical, "css_text({raw:?})");
            assert_eq!(
                validate_property_value("display", raw).as_deref(),
                Some(canonical),
                "validate(display: {raw:?})"
            );
        }

        // Invalid multi-keyword combinations must be rejected cleanly.
        for bad in [
            "auto",
            "block block",
            "inline block",
            "flex grid",
            "table-row block",
            "contents block",
            "none flex",
            "flex list-item",
            "grid list-item",
            "table list-item",
            "math list-item",
            "block flow-root flex",
            "10px",
        ] {
            assert_eq!(Display::parse(bad), None, "expected None for {bad:?}");
            assert_eq!(
                validate_property_value("display", bad),
                None,
                "expected invalid for {bad:?}"
            );
        }
    }

    #[test]
    fn css_display_3_blockify_and_inlinify() {
        assert_eq!(Display::Inline.blockify(), Display::Block);
        assert_eq!(Display::InlineBlock.blockify(), Display::Block);
        assert_eq!(Display::InlineFlex.blockify(), Display::Flex);
        assert_eq!(Display::InlineGrid.blockify(), Display::Grid);
        assert_eq!(Display::InlineTable.blockify(), Display::Table);
        assert_eq!(Display::InlineListItem.blockify(), Display::ListItem);
        assert_eq!(
            Display::InlineFlowRootListItem.blockify(),
            Display::FlowRootListItem
        );
        assert_eq!(Display::TableCell.blockify(), Display::Block);
        assert_eq!(Display::Math.blockify(), Display::BlockMath);
        assert_eq!(Display::Ruby.blockify(), Display::BlockRuby);
        assert_eq!(Display::Contents.blockify(), Display::Contents);
        assert_eq!(Display::None.blockify(), Display::None);

        assert_eq!(Display::Block.inlinify(), Display::InlineBlock);
        assert_eq!(Display::FlowRoot.inlinify(), Display::InlineBlock);
        assert_eq!(Display::Flex.inlinify(), Display::InlineFlex);
        assert_eq!(Display::Grid.inlinify(), Display::InlineGrid);
        assert_eq!(Display::Table.inlinify(), Display::InlineTable);
        assert_eq!(Display::ListItem.inlinify(), Display::InlineListItem);
        assert_eq!(
            Display::FlowRootListItem.inlinify(),
            Display::InlineFlowRootListItem
        );
    }

    #[test]
    fn cssom_property_validation_and_supports() {
        assert_eq!(
            validate_property_value("reading-flow", "FLEX-VISUAL").as_deref(),
            Some("flex-visual")
        );
        assert_eq!(validate_property_value("reading-flow", "auto"), None);
        assert_eq!(
            validate_property_value("reading-order", "42").as_deref(),
            Some("42")
        );
        assert_eq!(validate_property_value("reading-order", "1.5"), None);
        assert_eq!(validate_property_value("flex-grow", "-1"), None);
        assert_eq!(validate_property_value("flex-grow", "2").as_deref(), Some("2"));
        assert_eq!(validate_property_value("grid-auto-flow", "dense row").as_deref(), Some("dense"));
        assert_eq!(validate_property_value("grid-auto-flow", "row column"), None);

        assert!(eval_supports_condition("(display: inline flow-root)"));
        assert!(!eval_supports_condition("(display: invalid-display)"));
        assert!(eval_supports_condition(
            "(display: flex) and (not (display: invalid-display))"
        ));
        assert!(eval_supports_condition(
            "(--日本語: 1) and (display: flow-root)"
        ));
        assert!(eval_supports_condition(
            "(content: \"😀\") and (display: inline-table)"
        ));
        assert!(!eval_supports_condition("(display-visibility: none)"));
    }
}
