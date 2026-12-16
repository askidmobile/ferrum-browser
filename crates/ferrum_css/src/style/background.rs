//! Per-layer tiling and box selection (CSS Backgrounds and Borders §2).
use super::{split_top_level_slash, split_top_level_spaces};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BgRepeat {
    #[default]
    Repeat,
    NoRepeat,
    Space,
    Round,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BgBox {
    Border,
    Padding,
    Content,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BgPattern {
    pub repeat: [BgRepeat; 2],
    pub origin: BgBox,
    pub clip: BgBox,
}

impl Default for BgPattern {
    fn default() -> Self {
        Self {
            repeat: [BgRepeat::Repeat; 2],
            origin: BgBox::Padding,
            clip: BgBox::Border,
        }
    }
}

fn axis(token: &str) -> Option<BgRepeat> {
    match token {
        "repeat" => Some(BgRepeat::Repeat),
        "no-repeat" => Some(BgRepeat::NoRepeat),
        "space" => Some(BgRepeat::Space),
        "round" => Some(BgRepeat::Round),
        _ => None,
    }
}

fn pair(words: &[&str]) -> Option<[BgRepeat; 2]> {
    use BgRepeat::{NoRepeat, Repeat};
    match words {
        ["repeat-x"] => Some([Repeat, NoRepeat]),
        ["repeat-y"] => Some([NoRepeat, Repeat]),
        [one] => Some([axis(one)?; 2]),
        [x, y] => Some([axis(x)?, axis(y)?]),
        _ => None,
    }
}

pub(super) fn repeat(value: &str) -> Option<[BgRepeat; 2]> {
    pair(&split_top_level_spaces(&value.to_ascii_lowercase()))
}

pub(super) fn visual_box(token: &str) -> Option<BgBox> {
    match token.trim().to_ascii_lowercase().as_str() {
        "border-box" => Some(BgBox::Border),
        "padding-box" => Some(BgBox::Padding),
        "content-box" => Some(BgBox::Content),
        _ => None,
    }
}

pub(super) fn shorthand(layer: &str) -> Option<BgPattern> {
    let lower = layer.to_ascii_lowercase();
    let (left, right) = split_top_level_slash(&lower);
    let mut repeats = Vec::new();
    let mut boxes = Vec::new();
    for token in split_top_level_spaces(left)
        .into_iter()
        .chain(right.into_iter().flat_map(split_top_level_spaces))
    {
        if axis(token).is_some() || matches!(token, "repeat-x" | "repeat-y") {
            repeats.push(token);
        } else if let Some(area) = visual_box(token) {
            boxes.push(area);
        }
    }
    let mut result = BgPattern::default();
    if !repeats.is_empty() {
        result.repeat = pair(&repeats)?;
    }
    if boxes.len() > 2 {
        return None;
    }
    if let Some(&first) = boxes.first() {
        result.origin = first;
        result.clip = boxes.get(1).copied().unwrap_or(first);
    }
    Some(result)
}
