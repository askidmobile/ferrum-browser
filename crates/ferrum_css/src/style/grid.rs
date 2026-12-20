//! A grid line remains relative to the explicit grid until layout. In
//! particular, "-1" is unrelated to the number of implicit tracks.
use super::ComputedStyle;
use crate::UnitContext;
use crate::validate::canonical_custom_ident;
use crate::values::{
    math::integer_with_sibling, serialize_css_ident, split_top_level_char, split_top_level_spaces,
    unescape_css_ident,
};

pub const MAX_MATH_GRID_LINE: i32 = 1_000_000_000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum GridLine {
    #[default]
    Auto,
    Ident(Box<str>),
    Line(i32, Option<Box<str>>),
    Span(u32, Option<Box<str>>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GridPlacement {
    pub start: GridLine,
    pub end: GridLine,
}

impl GridPlacement {
    pub fn is_auto(&self) -> bool {
        self.start == GridLine::Auto && self.end == GridLine::Auto
    }

    pub fn css_text(&self) -> String {
        let s = self.start.css_text();
        let e = self.end.css_text();
        crate::shorthand::serialize_grid_pair(&s, &e)
    }
}

impl GridLine {
    pub fn css_text(&self) -> String {
        match self {
            Self::Auto => "auto".to_owned(),
            Self::Ident(name) => serialize_css_ident(name),
            Self::Line(n, None) => n.to_string(),
            Self::Line(n, Some(name)) => format!("{n} {}", serialize_css_ident(name)),
            Self::Span(1, Some(name)) => format!("span {}", serialize_css_ident(name)),
            Self::Span(n, Some(name)) => format!("span {n} {}", serialize_css_ident(name)),
            Self::Span(n, None) => format!("span {n}"),
        }
    }

    fn parse(input: &str, ctx: UnitContext, sibling_index: i32) -> Option<Self> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.eq_ignore_ascii_case("auto") {
            return Some(Self::Auto);
        }
        let toks = split_top_level_spaces(trimmed);
        if toks.is_empty() || toks.len() > 3 {
            return None;
        }
        // `span && [ <integer> || <custom-ident> ]` forbids `span` between integer and ident.
        if toks.len() == 3 && toks[1].eq_ignore_ascii_case("span") {
            return None;
        }
        let mut span = false;
        let mut number: Option<(i32, bool)> = None; // (value, from_math_fn)
        let mut name: Option<Box<str>> = None;
        for part in toks {
            if part.eq_ignore_ascii_case("span") {
                if span {
                    return None;
                }
                span = true;
            } else if let Ok(n) = part.parse::<i32>() {
                // Reject `+-3` (`parse::<i32>` rejects `+-3`, accepts `+90` and `-44`).
                if n == 0 || number.replace((n, false)).is_some() {
                    return None;
                }
            } else if part.contains('(') {
                let n = integer_with_sibling(
                    part,
                    ctx,
                    sibling_index,
                    -MAX_MATH_GRID_LINE,
                    MAX_MATH_GRID_LINE,
                )?;
                if number.replace((n, true)).is_some() {
                    return None;
                }
            } else {
                if name.is_some()
                    || part.eq_ignore_ascii_case("auto")
                    || canonical_custom_ident(part).is_none()
                {
                    return None;
                }
                name = Some(unescape_css_ident(part).into_boxed_str());
            }
        }
        if number.is_none() && name.is_none() {
            return None;
        }
        if span {
            let count = match number {
                None => 1u32,
                Some((n, false)) => u32::try_from(n).ok().filter(|&c| c >= 1)?,
                // CSS Values 4 §10.9: math expressions on `span <integer [1,∞]>` clamp `<= 0` to `1`.
                Some((n, true)) => n.max(1) as u32,
            };
            Some(Self::Span(count, name))
        } else if let Some((n, from_math)) = number {
            // CSS Grid §8.3 / CSS Values 4 §10.9: literal `0` is invalid (rejected above);
            // a math expression resolving to `0` clamps to `1`.
            let line = if n == 0 && from_math { 1 } else { n };
            Some(Self::Line(line, name))
        } else {
            Some(Self::Ident(name?))
        }
    }

    fn omitted(&self) -> Self {
        if matches!(self, Self::Ident(_)) {
            self.clone()
        } else {
            Self::Auto
        }
    }
}

/// An invalid shorthand must leave all four cascaded lines unchanged.
pub(super) fn apply(
    st: &mut ComputedStyle,
    property: &str,
    value: &str,
    ctx: UnitContext,
    sibling_index: i32,
) -> Option<()> {
    let parts = split_top_level_char(value, b'/');
    if parts.is_empty() {
        return None;
    }
    let mut iter = parts.into_iter();
    let first = GridLine::parse(iter.next()?, ctx, sibling_index)?;
    let more = |iter: &mut std::vec::IntoIter<&str>, start: &GridLine| {
        if let Some(seg) = iter.next() {
            GridLine::parse(seg, ctx, sibling_index)
        } else {
            Some(start.omitted())
        }
    };
    if property == "grid-area" {
        let column = more(&mut iter, &first)?;
        let row_end = more(&mut iter, &first)?;
        let column_end = more(&mut iter, &column)?;
        if iter.next().is_some() {
            return None;
        }
        st.grid_row = GridPlacement {
            start: first,
            end: row_end,
        };
        st.grid_column = GridPlacement {
            start: column,
            end: column_end,
        };
    } else {
        let target = if property.starts_with("grid-column") {
            &mut st.grid_column
        } else {
            &mut st.grid_row
        };
        if property.ends_with("-start") || property.ends_with("-end") {
            if iter.next().is_some() {
                return None;
            }
            if property.ends_with("-start") {
                target.start = first;
            } else {
                target.end = first;
            }
        } else {
            let end = more(&mut iter, &first)?;
            if iter.next().is_some() {
                return None;
            }
            *target = GridPlacement { start: first, end };
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grid_shorthands_and_mixed_lines_preserve_the_cascade() {
        let ctx = UnitContext::default();
        let mut s = ComputedStyle::default();
        apply(&mut s, "grid-area", "cover", ctx, 1).unwrap();
        assert_eq!(s.grid_column.end, GridLine::Ident("cover".into()));
        assert_eq!(s.grid_column, s.grid_row);
        apply(&mut s, "grid-area", "span 2 / -3 / auto / x -1", ctx, 1).unwrap();
        assert_eq!(s.grid_row.start, GridLine::Span(2, None));
        assert_eq!(s.grid_column.end, GridLine::Line(-1, Some("x".into())));
        for invalid in [
            "0",
            "-1 / span -4",
            "1.0",
            "2/3/4",
            "foo bar",
            "auto bar",
            "span span",
            "span",
            "1 / ",
            "2 / 0",
            "first span 1",
            "2 span last",
        ] {
            assert!(
                apply(&mut s, "grid-column", invalid, ctx, 1).is_none(),
                "{invalid}"
            );
            assert_eq!(s.grid_column.start, GridLine::Line(-3, None));
        }
        apply(&mut s, "grid-column-end", "auto", ctx, 1).unwrap();
        assert_eq!(s.grid_column.start, GridLine::Line(-3, None));
        assert_eq!(s.grid_column.end, GridLine::Auto);
    }
}
