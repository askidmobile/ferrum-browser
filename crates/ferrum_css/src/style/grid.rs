//! A grid line remains relative to the explicit grid until layout. In
//! particular, "-1" is unrelated to the number of implicit tracks.
use super::ComputedStyle;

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
}
impl GridLine {
    fn parse(input: &str) -> Option<Self> {
        if input.trim().eq_ignore_ascii_case("auto") {
            return Some(Self::Auto);
        }
        let mut span = false;
        let mut number = None;
        let mut name = None;
        for part in input.split_ascii_whitespace() {
            if part.eq_ignore_ascii_case("span") {
                if span {
                    return None;
                }
                span = true;
            } else if let Ok(n) = part.parse::<i32>() {
                if n == 0 || number.replace(n).is_some() {
                    return None;
                }
            } else {
                if name.is_some()
                    || matches!(
                        part.to_ascii_lowercase().as_str(),
                        "auto"
                            | "inherit"
                            | "initial"
                            | "unset"
                            | "revert"
                            | "revert-layer"
                            | "default"
                    )
                    || part == "-"
                    || part
                        .trim_start_matches('-')
                        .starts_with(|ch: char| ch.is_ascii_digit())
                    || !part.chars().all(|ch| {
                        ch == '_' || ch == '-' || ch.is_ascii_alphanumeric() || !ch.is_ascii()
                    })
                {
                    return None;
                }
                name = Some(Box::from(part));
            }
        }
        if number.is_none() && name.is_none() {
            return None;
        }
        if span {
            Some(Self::Span(number.unwrap_or(1).try_into().ok()?, name))
        } else if let Some(n) = number {
            Some(Self::Line(n, name))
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
pub(super) fn apply(st: &mut ComputedStyle, property: &str, value: &str) -> Option<()> {
    let mut parts = value.split('/');
    let first = GridLine::parse(parts.next()?)?;
    let more = |parts: &mut std::str::Split<'_, char>, start: &GridLine| {
        if let Some(value) = parts.next() {
            GridLine::parse(value)
        } else {
            Some(start.omitted())
        }
    };
    if property == "grid-area" {
        let column = more(&mut parts, &first)?;
        let row_end = more(&mut parts, &first)?;
        let column_end = more(&mut parts, &column)?;
        if parts.next().is_some() {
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
            if parts.next().is_some() {
                return None;
            }
            if property.ends_with("-start") {
                target.start = first;
            } else {
                target.end = first;
            }
        } else {
            let end = more(&mut parts, &first)?;
            if parts.next().is_some() {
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
        let mut s = ComputedStyle::default();
        apply(&mut s, "grid-area", "cover").unwrap();
        assert_eq!(s.grid_column.end, GridLine::Ident("cover".into()));
        assert_eq!(s.grid_column, s.grid_row);
        apply(&mut s, "grid-area", "span 2 / -3 / auto / x -1").unwrap();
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
        ] {
            assert!(apply(&mut s, "grid-column", invalid).is_none(), "{invalid}");
            assert_eq!(s.grid_column.start, GridLine::Line(-3, None));
        }
        apply(&mut s, "grid-column-end", "auto").unwrap();
        assert_eq!(s.grid_column.start, GridLine::Line(-3, None));
        assert_eq!(s.grid_column.end, GridLine::Auto);
    }
}
