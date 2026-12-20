//! CSS Images gradients. Size and stop locations can mix lengths and
//! percentages, so resolve them when the background box is available.
use crate::values::{
    CssColor, LengthVal, UnitContext, parse_color_themed, parse_length, split_top_level_commas,
    split_top_level_spaces,
};
use std::sync::Arc;

mod paint;
pub use paint::Resolved;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq)]
pub struct Gradient {
    kind: Kind,
    repeat: bool,
    points: Vec<Point>,
}
#[derive(Clone, Debug, PartialEq)]
enum Kind {
    Linear(f32),
    Corner(f32, f32),
    Radial { center: Position, extent: Extent },
    Conic { center: Position, from: f32 },
}
#[derive(Clone, Debug, PartialEq)]
enum Extent {
    Size(LengthVal, LengthVal),
    Auto {
        circle: bool,
        nearest: bool,
        corner: bool,
    },
}
#[derive(Clone, Debug, PartialEq)]
struct Position {
    x: LengthVal,
    y: LengthVal,
}
impl Default for Position {
    fn default() -> Self {
        Self {
            x: LengthVal::Percent(50.),
            y: LengthVal::Percent(50.),
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
struct Point {
    color: Option<CssColor>,
    at: Option<LengthVal>,
}

fn length(s: &str, ctx: UnitContext) -> Option<LengthVal> {
    parse_length(s, ctx).filter(|v| !matches!(v, LengthVal::Auto | LengthVal::None))
}
pub(crate) fn angle(s: &str) -> Option<f32> {
    if s == "0" {
        return Some(0.);
    }
    for (unit, scale) in [
        ("deg", 1.),
        ("grad", 0.9),
        ("turn", 360.),
        ("rad", 180. / std::f32::consts::PI),
    ] {
        if let Some(n) = s.strip_suffix(unit) {
            let result = n.parse::<f32>().ok()? * scale;
            return result.is_finite().then_some(result);
        }
    }
    None
}

impl Position {
    fn parse(parts: &[&str], ctx: UnitContext) -> Option<Self> {
        let (a, b) = match parts {
            [x] if matches!(*x, "top" | "bottom") => ("center", *x),
            [x] => (*x, "center"),
            [x, y] if matches!(*x, "top" | "bottom") || matches!(*y, "left" | "right") => (*y, *x),
            [x, y] => (*x, *y),
            _ => return None,
        };
        let x = match a {
            "left" => LengthVal::zero(),
            "right" => LengthVal::Percent(100.),
            "center" => LengthVal::Percent(50.),
            s => length(s, ctx)?,
        };
        let y = match b {
            "top" => LengthVal::zero(),
            "bottom" => LengthVal::Percent(100.),
            "center" => LengthVal::Percent(50.),
            s => length(s, ctx)?,
        };
        Some(Self { x, y })
    }
}

/// Resolve both keyword orderings, including offsets from the far edge.
/// A percentage is relative to the space left after object fitting, which
/// can be negative for cover.
pub(crate) fn object_position(raw: &str, ctx: UnitContext) -> Option<[LengthVal; 2]> {
    let raw = raw.to_ascii_lowercase();
    let tokens = split_top_level_spaces(&raw);
    if tokens.len() <= 2 {
        let p = Position::parse(&tokens, ctx)?;
        return Some([p.x, p.y]);
    }
    if tokens.len() > 4 {
        return None;
    }
    let mut result: [Option<LengthVal>; 2] = [None, None];
    let mut index = 0;
    let mut center = false;
    while index < tokens.len() {
        let word = tokens[index];
        index += 1;
        let axis = match word {
            "left" | "right" => 0,
            "top" | "bottom" => 1,
            "center" if !center => {
                center = true;
                continue;
            }
            _ => return None,
        };
        if result[axis].is_some() {
            return None;
        }
        let end = matches!(word, "right" | "bottom");
        let value = if let Some(&offset) = tokens.get(index)
            && let Some(len) = length(offset, ctx)
        {
            index += 1;
            if end {
                match len {
                    LengthVal::Percent(n) => LengthVal::Percent(100. - n),
                    LengthVal::Px(n) => LengthVal::Calc {
                        percent: 100.,
                        px: -n,
                    },
                    _ => length(&format!("calc(100% - {offset})"), ctx)?,
                }
            } else {
                len
            }
        } else {
            LengthVal::Percent(if end { 100. } else { 0. })
        };
        result[axis] = Some(value);
    }
    let [x, y] = result;
    if (x.is_some() as u8) + (y.is_some() as u8) + (center as u8) != 2 {
        return None;
    }
    Some([
        x.unwrap_or(LengthVal::Percent(50.)),
        y.unwrap_or(LengthVal::Percent(50.)),
    ])
}

fn linear(parts: &[&str]) -> Option<Kind> {
    let angle = match parts {
        [angle_value] => angle(angle_value)?,
        ["to", "left"] => 270.,
        ["to", "top"] => 0.,
        ["to", "right"] => 90.,
        ["to", "bottom"] => 180.,
        ["to", "top", "right"] | ["to", "right", "top"] => return Some(Kind::Corner(1., -1.)),
        ["to", "bottom", "right"] | ["to", "right", "bottom"] => return Some(Kind::Corner(1., 1.)),
        ["to", "bottom", "left"] | ["to", "left", "bottom"] => return Some(Kind::Corner(-1., 1.)),
        ["to", "top", "left"] | ["to", "left", "top"] => return Some(Kind::Corner(-1., -1.)),
        _ => return None,
    };
    Some(Kind::Linear(angle))
}
fn radial(parts: &[&str], ctx: UnitContext) -> Option<Kind> {
    let (args, center) = center(parts, ctx)?;
    let mut circle = None;
    let mut keyword = None;
    let mut sizes = Vec::new();
    for &part in args {
        match part {
            "circle" | "ellipse" if circle.is_none() => circle = Some(part == "circle"),
            "closest-corner" | "farthest-corner" | "closest-side" | "farthest-side"
                if keyword.is_none() =>
            {
                keyword = Some(part)
            }
            _ => sizes.push(length(part, ctx)?),
        }
    }
    let extent = match sizes.as_slice() {
        [] => {
            let key = keyword.unwrap_or("farthest-corner");
            Extent::Auto {
                circle: circle.unwrap_or(false),
                nearest: key.starts_with("closest"),
                corner: key.ends_with("corner"),
            }
        }
        [r @ LengthVal::Px(v)] if *v >= 0. && circle != Some(false) && keyword.is_none() => {
            Extent::Size(r.clone(), r.clone())
        }
        [x, y] if circle != Some(true) && keyword.is_none() => {
            if sizes
                .iter()
                .any(|n| matches!(n,LengthVal::Px(v)|LengthVal::Percent(v) if *v<0.))
            {
                return None;
            }
            Extent::Size(x.clone(), y.clone())
        }
        _ => return None,
    };
    Some(Kind::Radial { center, extent })
}
fn center<'a>(parts: &'a [&'a str], ctx: UnitContext) -> Option<(&'a [&'a str], Position)> {
    if let Some(i) = parts.iter().position(|&v| v == "at") {
        Some((&parts[..i], Position::parse(&parts[i + 1..], ctx)?))
    } else {
        Some((parts, Position::default()))
    }
}
fn conic(parts: &[&str], ctx: UnitContext) -> Option<Kind> {
    let (args, center) = center(parts, ctx)?;
    let from = match args {
        [] => 0.,
        ["from", v] => angle(v)? / 360.,
        _ => return None,
    };
    Some(Kind::Conic { center, from })
}

impl Gradient {
    pub fn colors(&self) -> impl Iterator<Item = CssColor> + '_ {
        self.points.iter().filter_map(|s| s.color)
    }
    fn parse(
        name: &str,
        inside: &str,
        current: CssColor,
        dark: bool,
        ctx: UnitContext,
    ) -> Option<Self> {
        let repeat = name.starts_with("repeating-");
        let name = name.strip_prefix("repeating-").unwrap_or(name);
        let args = split_top_level_commas(inside);
        if !(2..=2048).contains(&args.len()) {
            return None;
        }
        let first = split_top_level_spaces(args[0]);
        let has_direction = first
            .first()
            .is_some_and(|s| parse_color_themed(s, current, dark).is_none());
        let mut parts = if has_direction { &first[..] } else { &[] };
        if let [rest @ .., "in", "srgb"] = parts {
            parts = rest
        }
        let kind = match name {
            "linear-gradient" if parts.is_empty() => Kind::Linear(180.),
            "linear-gradient" => linear(parts)?,
            "radial-gradient" => radial(parts, ctx)?,
            "conic-gradient" => conic(parts, ctx)?,
            _ => return None,
        };
        let position = |s: &str| -> Option<LengthVal> {
            if matches!(kind, Kind::Conic { .. }) {
                if let Some(pct) = s.strip_suffix('%') {
                    let n = pct.parse::<f32>().ok()?;
                    return n.is_finite().then_some(LengthVal::Percent(n));
                }
                return Some(LengthVal::Percent(angle(s)? / 3.6));
            }
            length(s, ctx)
        };
        let mut points: Vec<Point> = Vec::new();
        let mut count = 0;
        for &item in &args[usize::from(has_direction)..] {
            let tokens = split_top_level_spaces(item);
            let color = parse_color_themed(tokens.first()?, current, dark);
            if color.is_some() {
                count += 1;
                match tokens.as_slice() {
                    [_] => points.push(Point { color, at: None }),
                    [_, at] => points.push(Point {
                        color,
                        at: Some(position(at)?),
                    }),
                    [_, a, b] => {
                        points.push(Point {
                            color,
                            at: Some(position(a)?),
                        });
                        points.push(Point {
                            color,
                            at: Some(position(b)?),
                        });
                    }
                    _ => return None,
                }
            } else if tokens.len() == 1 && points.last().is_some_and(|s| s.color.is_some()) {
                points.push(Point {
                    color: None,
                    at: Some(position(item)?),
                });
            } else {
                return None;
            }
        }
        if count < 2 || points.last()?.color.is_none() {
            return None;
        }
        Some(Self {
            kind,
            repeat,
            points,
        })
    }
}

/// Return layers in CSS order (front to back). Avoid searching inside URLs
/// or quoted strings. The document controls the input, so bound layer count.
pub fn parse_layers(
    raw: &str,
    current: CssColor,
    dark: bool,
    ctx: UnitContext,
) -> Option<Arc<[Gradient]>> {
    if raw.len() < 15 || !raw.as_bytes().contains(&b'(') {
        return None;
    }
    let mut layers = Vec::new();
    for layer in split_top_level_commas(raw) {
        for part in split_top_level_spaces(layer) {
            let Some((name, body)) = part.split_once('(') else {
                continue;
            };
            let name = name.to_ascii_lowercase();
            if !name.ends_with("-gradient") {
                continue;
            }
            let inside = body.strip_suffix(')')?.to_ascii_lowercase();
            if layers.len() >= 32 {
                return None;
            }
            layers.push(Gradient::parse(&name, &inside, current, dark, ctx)?);
            break;
        }
    }
    (!layers.is_empty()).then(|| Arc::from(layers))
}
