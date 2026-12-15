//! Unicode 18 default extended grapheme, word and sentence boundaries.
//! See UAX #29, tools/segment_tables.py and data/LICENSE.txt. The grapheme
//! iterator is allocation-free and passes byte offsets directly to editors.
const PROPS: &[u8] = include_bytes!("data/breaks.bin");
#[derive(Clone, Copy, Default)]
struct Prop(u32);
impl Prop {
    fn new(c: char) -> Self {
        Self(super::range_value(PROPS, c))
    }
    fn grapheme(self) -> u8 {
        (self.0 & 15) as u8
    }
    fn word(self) -> u8 {
        ((self.0 >> 4) & 31) as u8
    }
    fn sentence(self) -> u8 {
        ((self.0 >> 9) & 15) as u8
    }
    fn incb(self) -> u8 {
        ((self.0 >> 13) & 3) as u8
    }
    fn pictographic(self) -> bool {
        self.0 & 0x8000 != 0
    }
}

#[derive(Default)]
struct Clusters {
    prev: Option<Prop>,
    regional: bool,
    pictograph: bool,
    join: bool,
    linker: bool,
}
impl Clusters {
    fn push(&mut self, next: Prop) -> bool {
        const CR: u8 = 1;
        const LF: u8 = 2;
        const CONTROL: u8 = 3;
        const EXTEND: u8 = 4;
        const ZWJ: u8 = 5;
        const RI: u8 = 6;
        const PREPEND: u8 = 7;
        const SPACE_MARK: u8 = 8;
        const L: u8 = 9;
        const V: u8 = 10;
        const T: u8 = 11;
        const LV: u8 = 12;
        const LVT: u8 = 13;
        let g = next.grapheme();
        let boundary = match (self.prev.map(Prop::grapheme), g) {
            (None, _) => true,
            (Some(CR), LF) => false,
            (Some(CR | LF | CONTROL), _) | (_, CR | LF | CONTROL) => true,
            (Some(L), L | V | LV | LVT) | (Some(LV | V), V | T) | (Some(LVT | T), T) => false,
            (_, EXTEND | ZWJ | SPACE_MARK) | (Some(PREPEND), _) => false,
            _ if self.linker && next.incb() == 3 => false,
            _ if self.join && next.pictographic() => false,
            (Some(RI), RI) if self.regional => false,
            _ => true,
        };
        self.join = g == ZWJ && self.pictograph;
        self.pictograph = next.pictographic() || g == EXTEND && self.pictograph;
        self.regional = g == RI && !self.regional;
        self.linker = match next.incb() {
            1 => true,
            2 => self.linker,
            _ => false,
        };
        self.prev = Some(next);
        boundary
    }
}

/// Byte offsets at which a caret can stop. Includes 0 and the final length.
pub fn grapheme_boundaries(text: &str) -> impl Iterator<Item = usize> + '_ {
    let mut state = Clusters::default();
    text.char_indices()
        .filter_map(move |(offset, ch)| {
            let prop = if ch.is_ascii() {
                Prop(match ch {
                    '\r' => 1,
                    '\n' => 2,
                    '\0'..='\u{1f}' | '\u{7f}' => 3,
                    _ => 0,
                })
            } else {
                Prop::new(ch)
            };
            state.push(prop).then_some(offset)
        })
        .chain(std::iter::once(text.len()))
}

pub fn previous_grapheme(text: &str, at: usize) -> usize {
    let at = at.min(text.len());
    if at == 0 {
        return 0;
    }
    if text.as_bytes()[at.saturating_sub(2)..at].is_ascii() {
        return if text[..at].ends_with("\r\n") {
            at - 2
        } else {
            at - 1
        };
    }
    grapheme_boundaries(text)
        .take_while(|&pos| pos < at)
        .last()
        .unwrap_or(0)
}
pub fn next_grapheme(text: &str, at: usize) -> usize {
    if at >= text.len() {
        return text.len();
    }
    if text.as_bytes()[at..(at + 2).min(text.len())].is_ascii() {
        return if text[at..].starts_with("\r\n") {
            at + 2
        } else {
            at + 1
        };
    }
    grapheme_boundaries(text)
        .find(|&pos| pos > at)
        .unwrap_or(text.len())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Granularity {
    Grapheme,
    Word,
    Sentence,
}
const NONE: u8 = 0;
fn words(points: &[Prop], mut boundary: impl FnMut(usize)) {
    const CR: u8 = 1;
    const LF: u8 = 2;
    const NEWLINE: u8 = 3;
    const EXTEND: u8 = 4;
    const ZWJ: u8 = 5;
    const FORMAT: u8 = 6;
    const RI: u8 = 7;
    const KATA: u8 = 8;
    const HEBREW: u8 = 9;
    const LETTER: u8 = 10;
    const QUOTE: u8 = 11;
    const DOUBLE: u8 = 12;
    const MID: u8 = 13;
    const MID_LETTER: u8 = 14;
    const MID_NUM: u8 = 15;
    const NUMBER: u8 = 16;
    const JOIN: u8 = 17;
    const SPACE: u8 = 18;
    let ignored = |c| matches!(c, EXTEND | ZWJ | FORMAT);
    let letter = |c| matches!(c, HEBREW | LETTER);
    let mid_letter = |c| matches!(c, QUOTE | MID | MID_LETTER);
    let mid_num = |c| matches!(c, QUOTE | MID | MID_NUM);
    let together = |c| matches!(c, HEBREW | LETTER | NUMBER | KATA | JOIN);
    let (mut previous, mut left, mut before, mut odd) = (NONE, NONE, NONE, false);
    for (i, point) in points.iter().enumerate() {
        let b = point.word();
        let after = || {
            points[i + 1..]
                .iter()
                .map(|p| p.word())
                .find(|&w| !ignored(w))
                .unwrap_or(NONE)
        };
        let separate = if i == 0 {
            true
        } else if previous == CR && b == LF {
            false
        } else if matches!(previous, CR | LF | NEWLINE) || matches!(b, CR | LF | NEWLINE) {
            true
        } else if previous == ZWJ && point.pictographic()
            || previous == SPACE && b == SPACE
            || ignored(b)
        {
            false
        } else {
            !(letter(left) && letter(b)
                || letter(left) && mid_letter(b) && letter(after())
                || letter(before) && mid_letter(left) && letter(b)
                || left == HEBREW && b == QUOTE
                || left == HEBREW && b == DOUBLE && after() == HEBREW
                || before == HEBREW && left == DOUBLE && b == HEBREW
                || left == NUMBER && (b == NUMBER || letter(b))
                || letter(left) && b == NUMBER
                || before == NUMBER && mid_num(left) && b == NUMBER
                || left == NUMBER && mid_num(b) && after() == NUMBER
                || left == KATA && b == KATA
                || together(left) && b == JOIN
                || left == JOIN && together(b)
                || left == RI && b == RI && odd)
        };
        if separate {
            boundary(i)
        }
        previous = b;
        if !ignored(b) || separate {
            odd = b == RI && !odd;
            before = left;
            left = b;
        }
    }
}
fn sentences(points: &[Prop], mut boundary: impl FnMut(usize)) {
    const CR: u8 = 1;
    const LF: u8 = 2;
    const SEP: u8 = 3;
    const EXTEND: u8 = 4;
    const FORMAT: u8 = 5;
    const SPACE: u8 = 6;
    const LOWER: u8 = 7;
    const UPPER: u8 = 8;
    const OTHER_LETTER: u8 = 9;
    const NUMBER: u8 = 10;
    const ATERM: u8 = 11;
    const STERM: u8 = 12;
    const CLOSE: u8 = 13;
    const CONTINUE: u8 = 14;
    let para = |c| matches!(c, CR | LF | SEP);
    let terminator = |c| matches!(c, ATERM | STERM);
    // SB8 looks past punctuation. Compute this right context once, even
    // when a sentence ends with a very long string of quotes and spaces.
    let mut followed_by_lower = vec![false; points.len()];
    let mut lower = false;
    for (i, p) in points.iter().enumerate().rev() {
        let c = p.sentence();
        if matches!(c, LOWER | UPPER | OTHER_LETTER) || para(c) || terminator(c) {
            lower = c == LOWER
        }
        followed_by_lower[i] = lower;
    }
    let (mut left, mut before, mut term, mut spaces) = (NONE, NONE, NONE, false);
    for (i, p) in points.iter().enumerate() {
        let b = p.sentence();
        let separate = if i == 0 {
            true
        } else if left == CR && b == LF {
            false
        } else if para(left) {
            true
        } else if matches!(b, EXTEND | FORMAT) {
            continue;
        } else {
            term != NONE
                && !(left == ATERM && b == NUMBER
                    || matches!(before, UPPER | LOWER) && left == ATERM && b == UPPER
                    || term == ATERM && followed_by_lower[i]
                    || b == CONTINUE
                    || terminator(b)
                    || !spaces && b == CLOSE
                    || b == SPACE
                    || para(b))
        };
        if separate {
            boundary(i)
        }
        if terminator(b) {
            term = b;
            spaces = false
        } else if b == SPACE {
            spaces = true
        } else if b != CLOSE || spaces {
            term = NONE;
            spaces = false
        }
        before = left;
        left = b;
    }
}

/// Character-indexed (Unicode scalar) boundaries, including the final end.
/// Callers with UTF-16 or UTF-8 cursors convert indices after segmentation.
pub fn boundaries(chars: impl Iterator<Item = char>, granularity: Granularity) -> Vec<u32> {
    let mut result = Vec::new();
    let mut len = 0;
    if granularity == Granularity::Grapheme {
        let mut state = Clusters::default();
        for c in chars {
            if state.push(Prop::new(c)) {
                result.push(len)
            }
            len += 1
        }
    } else {
        let points: Vec<_> = chars.map(Prop::new).collect();
        len = points.len() as u32;
        let add = |i: usize| result.push(i as u32);
        if granularity == Granularity::Word {
            words(&points, add)
        } else {
            sentences(&points, add)
        }
    }
    result.push(len);
    result
}
/// Move to the next dictionary-independent word start. Punctuation and
/// whitespace between words are skipped. Never enter a combining sequence.
pub fn word_position(text: &str, at: usize, right: bool) -> usize {
    let edges = boundaries(text.chars(), Granularity::Word);
    let mut result = 0;
    let mut prev = 0;
    let mut start = 0;
    for end in edges.into_iter().skip(1) {
        let n = (end - prev) as usize;
        let len = text[start..]
            .chars()
            .take(n)
            .map(char::len_utf8)
            .sum::<usize>();
        if text[start..start + len].chars().any(word_like) {
            if right && start > at {
                return start;
            }
            if !right && start < at {
                result = start
            }
        }
        if !right && start >= at {
            break;
        }
        start += len;
        prev = end;
    }
    if right { text.len() } else { result }
}
pub fn word_like(c: char) -> bool {
    matches!(Prop::new(c).word(), 8 | 9 | 10 | 16) || c.is_alphanumeric()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn editing_never_splits_a_combining_sequence_or_emoji() {
        let mut text = "ёе\u{308}🇷🇺👨‍👩‍👧‍👦👍🏾\r\n".to_string();
        for cluster in ["\r\n", "👍🏾", "👨‍👩‍👧‍👦", "🇷🇺", "е\u{308}", "ё"]
        {
            let from = previous_grapheme(&text, text.len());
            assert_eq!(&text[from..], cluster);
            assert_eq!(next_grapheme(&text, from), text.len());
            text.truncate(from);
        }
        assert!(text.is_empty())
    }
    #[test]
    #[ignore = "FERRUM_UAX29 points to Unicode 18 ucd/auxiliary test files"]
    fn conformance() {
        let dir = std::path::PathBuf::from(std::env::var_os("FERRUM_UAX29").unwrap());
        let mut failed = 0;
        for mode in [
            Granularity::Grapheme,
            Granularity::Word,
            Granularity::Sentence,
        ] {
            let src = std::fs::read_to_string(dir.join(format!("{mode:?}BreakTest.txt"))).unwrap();
            let mut cases = 0;
            let mut errors = 0;
            for line in src.lines() {
                let row = line.split('#').next().unwrap().trim();
                if row.is_empty() {
                    continue;
                }
                let mut expected = Vec::new();
                let mut points = Vec::new();
                for item in row.split_whitespace() {
                    match item {
                        "÷" => expected.push(points.len() as u32),
                        "×" => {}
                        cp => points.push(
                            char::from_u32(u32::from_str_radix(cp, 16).unwrap())
                                .unwrap_or('\u{fffd}'),
                        ),
                    }
                }
                let got = boundaries(points.into_iter(), mode);
                cases += 1;
                if expected != got {
                    if errors < 8 {
                        eprintln!("{mode:?} {row} expected {expected:?}, got {got:?}")
                    }
                    errors += 1
                }
            }
            failed += errors;
            assert!(cases > 100);
            eprintln!("{mode:?} {cases} cases, {errors} errors");
        }
        assert_eq!(failed, 0);
    }
}
