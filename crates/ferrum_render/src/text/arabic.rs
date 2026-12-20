//! Zero-dependency Arabic contextual shaping (Presentation Forms-B + mandatory
//! Lam-Alef ligatures) and lightweight UAX #9 Bidirectional visual reordering.
//!
//! Fast path: callers check `needs_bidi_or_shaping` first so pure LTR text
//! incurs zero heap allocations and identical behavior to direct scalar iteration.

/// Returns `true` if `ch` is an RTL letter or explicit RTL directional format
/// character (Hebrew, Arabic, Syriac/Thaana/Arabic Presentation Forms, RLM/RLE/RLO/RLI).
#[inline]
pub fn is_rtl_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x0590..=0x05FF
            | 0x0600..=0x06FF
            | 0x0750..=0x077F
            | 0x08A0..=0x08FF
            | 0xFB50..=0xFDFF
            | 0xFE70..=0xFEFF
            | 0x200F
            | 0x202B
            | 0x202E
            | 0x2067
    )
}

#[inline]
pub(crate) fn needs_bidi_or_shaping(text: &str, rtl: Option<bool>) -> bool {
    rtl == Some(true) || text.chars().any(is_rtl_char)
}

#[inline]
pub(crate) fn needs_arabic_shaping(text: &str) -> bool {
    text.chars().any(|ch| arabic_forms(ch).is_some())
}

/// One visually ordered glyph-input scalar produced from logical input.
/// `logical_start` and `count` identify the original Unicode scalar span
/// (normally `count == 1`, `count >= 2` for a mandatory Lam-Alef ligature,
/// and `count == 0` for transparent marks already folded into that ligature's span),
/// preserving `sum(count) == input.chars().count()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VisualChar {
    pub ch: char,
    /// Original unshaped Unicode scalar used for CSS `unicode-range` matching.
    pub source_ch: char,
    pub logical_start: usize,
    pub count: usize,
    pub rtl: bool,
}

#[derive(Clone, Copy)]
struct Forms {
    isolated: u16,
    final_: u16,
    initial: u16,
    medial: u16,
}

impl Forms {
    const fn new(isolated: u16, final_: u16, initial: u16, medial: u16) -> Self {
        Self {
            isolated,
            final_,
            initial,
            medial,
        }
    }
    #[inline]
    fn joins_right(self) -> bool {
        self.final_ != 0
    }
    #[inline]
    fn joins_left(self) -> bool {
        self.initial != 0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JoinType {
    None,
    RightOnly,
    Dual,
    JoinCausing,
    Transparent,
}

fn arabic_forms(ch: char) -> Option<Forms> {
    Some(match ch as u32 {
        0x0621 => Forms::new(0xFE80, 0x0000, 0x0000, 0x0000), // HAMZA
        0x0622 => Forms::new(0xFE81, 0xFE82, 0x0000, 0x0000), // ALEF WITH MADDA ABOVE
        0x0623 => Forms::new(0xFE83, 0xFE84, 0x0000, 0x0000), // ALEF WITH HAMZA ABOVE
        0x0624 => Forms::new(0xFE85, 0xFE86, 0x0000, 0x0000), // WAW WITH HAMZA ABOVE
        0x0625 => Forms::new(0xFE87, 0xFE88, 0x0000, 0x0000), // ALEF WITH HAMZA BELOW
        0x0626 => Forms::new(0xFE89, 0xFE8A, 0xFE8B, 0xFE8C), // YEH WITH HAMZA ABOVE
        0x0627 => Forms::new(0xFE8D, 0xFE8E, 0x0000, 0x0000), // ALEF
        0x0628 => Forms::new(0xFE8F, 0xFE90, 0xFE91, 0xFE92), // BEH
        0x0629 => Forms::new(0xFE93, 0xFE94, 0x0000, 0x0000), // TEH MARBUTA
        0x062A => Forms::new(0xFE95, 0xFE96, 0xFE97, 0xFE98), // TEH
        0x062B => Forms::new(0xFE99, 0xFE9A, 0xFE9B, 0xFE9C), // THEH
        0x062C => Forms::new(0xFE9D, 0xFE9E, 0xFE9F, 0xFEA0), // JEEM
        0x062D => Forms::new(0xFEA1, 0xFEA2, 0xFEA3, 0xFEA4), // HAH
        0x062E => Forms::new(0xFEA5, 0xFEA6, 0xFEA7, 0xFEA8), // KHAH
        0x062F => Forms::new(0xFEA9, 0xFEAA, 0x0000, 0x0000), // DAL
        0x0630 => Forms::new(0xFEAB, 0xFEAC, 0x0000, 0x0000), // THAL
        0x0631 => Forms::new(0xFEAD, 0xFEAE, 0x0000, 0x0000), // REH
        0x0632 => Forms::new(0xFEAF, 0xFEB0, 0x0000, 0x0000), // ZAIN
        0x0633 => Forms::new(0xFEB1, 0xFEB2, 0xFEB3, 0xFEB4), // SEEN
        0x0634 => Forms::new(0xFEB5, 0xFEB6, 0xFEB7, 0xFEB8), // SHEEN
        0x0635 => Forms::new(0xFEB9, 0xFEBA, 0xFEBB, 0xFEBC), // SAD
        0x0636 => Forms::new(0xFEBD, 0xFEBE, 0xFEBF, 0xFEC0), // DAD
        0x0637 => Forms::new(0xFEC1, 0xFEC2, 0xFEC3, 0xFEC4), // TAH
        0x0638 => Forms::new(0xFEC5, 0xFEC6, 0xFEC7, 0xFEC8), // ZAH
        0x0639 => Forms::new(0xFEC9, 0xFECA, 0xFECB, 0xFECC), // AIN
        0x063A => Forms::new(0xFECD, 0xFECE, 0xFECF, 0xFED0), // GHAIN
        0x0641 => Forms::new(0xFED1, 0xFED2, 0xFED3, 0xFED4), // FEH
        0x0642 => Forms::new(0xFED5, 0xFED6, 0xFED7, 0xFED8), // QAF
        0x0643 => Forms::new(0xFED9, 0xFEDA, 0xFEDB, 0xFEDC), // KAF
        0x0644 => Forms::new(0xFEDD, 0xFEDE, 0xFEDF, 0xFEE0), // LAM
        0x0645 => Forms::new(0xFEE1, 0xFEE2, 0xFEE3, 0xFEE4), // MEEM
        0x0646 => Forms::new(0xFEE5, 0xFEE6, 0xFEE7, 0xFEE8), // NOON
        0x0647 => Forms::new(0xFEE9, 0xFEEA, 0xFEEB, 0xFEEC), // HEH
        0x0648 => Forms::new(0xFEED, 0xFEEE, 0x0000, 0x0000), // WAW
        0x0649 => Forms::new(0xFEEF, 0xFEF0, 0x0000, 0x0000), // ALEF MAKSURA
        0x064A => Forms::new(0xFEF1, 0xFEF2, 0xFEF3, 0xFEF4), // YEH
        _ => return None,
    })
}

fn lam_alef_ligature(alef: char) -> Option<(u16, u16)> {
    match alef as u32 {
        0x0622 => Some((0xFEF5, 0xFEF6)), // LAM WITH ALEF WITH MADDA ABOVE
        0x0623 => Some((0xFEF7, 0xFEF8)), // LAM WITH ALEF WITH HAMZA ABOVE
        0x0625 => Some((0xFEF9, 0xFEFA)), // LAM WITH ALEF WITH HAMZA BELOW
        0x0627 => Some((0xFEFB, 0xFEFC)), // LAM WITH ALEF
        _ => None,
    }
}

#[inline]
fn is_arabic_transparent(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
    )
}

fn join_type(ch: char) -> JoinType {
    if is_arabic_transparent(ch) {
        return JoinType::Transparent;
    }
    if ch == '\u{0640}' || ch == '\u{200D}' {
        return JoinType::JoinCausing;
    }
    if let Some(f) = arabic_forms(ch) {
        if f.joins_left() {
            JoinType::Dual
        } else if f.joins_right() {
            JoinType::RightOnly
        } else {
            JoinType::None
        }
    } else {
        JoinType::None
    }
}

/// Shapes Arabic letters in logical order into Arabic Presentation Forms-B
/// (`U+FE80..=U+FEFC`), collapsing mandatory Lam-Alef pairs into single ligature
/// code points with `count = 2`.
pub(crate) fn shape_arabic_logical(chars: &[char], line_start: usize) -> Vec<VisualChar> {
    let mut out = Vec::with_capacity(chars.len());
    let n = chars.len();
    let mut i = 0;

    while i < n {
        let ch = chars[i];
        let Some(forms) = arabic_forms(ch) else {
            out.push(VisualChar {
                ch,
                source_ch: ch,
                logical_start: line_start + i,
                count: 1,
                rtl: false,
            });
            i += 1;
            continue;
        };

        // Find previous non-transparent character's left-joining capability.
        let mut prev_joins_left = false;
        let mut p = i;
        while p > 0 {
            p -= 1;
            match join_type(chars[p]) {
                JoinType::Transparent => continue,
                JoinType::Dual | JoinType::JoinCausing => {
                    prev_joins_left = true;
                    break;
                }
                JoinType::RightOnly | JoinType::None => break,
            }
        }

        // Check mandatory Lam-Alef ligature (skipping intervening transparent marks).
        if ch == '\u{0644}' {
            let mut q = i + 1;
            while q < n && is_arabic_transparent(chars[q]) {
                q += 1;
            }
            if q < n
                && let Some((iso, fin)) = lam_alef_ligature(chars[q])
            {
                let lig_cp = if prev_joins_left { fin } else { iso };
                let lig = char::from_u32(lig_cp as u32).unwrap_or(ch);
                out.push(VisualChar {
                    ch: lig,
                    source_ch: ch,
                    logical_start: line_start + i,
                    count: q - i + 1,
                    rtl: false,
                });
                // Preserve any transparent tashkeel marks that appeared between Lam and Alef
                // (their logical indices are already covered by the ligature's span).
                for (m_off, &mark) in chars[i + 1..q].iter().enumerate() {
                    out.push(VisualChar {
                        ch: mark,
                        source_ch: mark,
                        logical_start: line_start + i + 1 + m_off,
                        count: 0,
                        rtl: false,
                    });
                }
                i = q + 1;
                continue;
            }
        }

        // Find next non-transparent character's right-joining capability.
        let mut next_joins_right = false;
        let mut q = i + 1;
        while q < n {
            match join_type(chars[q]) {
                JoinType::Transparent => {
                    q += 1;
                    continue;
                }
                JoinType::Dual | JoinType::RightOnly | JoinType::JoinCausing => {
                    next_joins_right = true;
                    break;
                }
                JoinType::None => break,
            }
        }

        let connect_prev = prev_joins_left && forms.joins_right();
        let connect_next = next_joins_right && forms.joins_left();
        let shaped_cp = match (connect_prev, connect_next) {
            (true, true) if forms.medial != 0 => forms.medial,
            (true, false) if forms.final_ != 0 => forms.final_,
            (false, true) if forms.initial != 0 => forms.initial,
            _ => forms.isolated,
        };
        let shaped = char::from_u32(shaped_cp as u32).unwrap_or(ch);
        out.push(VisualChar {
            ch: shaped,
            source_ch: ch,
            logical_start: line_start + i,
            count: 1,
            rtl: false,
        });
        i += 1;
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum BidiClass {
    L,
    R,
    AL,
    EN,
    AN,
    ES,
    ET,
    CS,
    NSM,
    WS,
    ON,
}

#[inline]
fn is_nsm(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x0300..=0x036F
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
            | 0x0E31
            | 0x0E34..=0x0E3A
            | 0x0E47..=0x0E4E
            | 0x200C..=0x200D
            | 0xFE00..=0xFE0F
    )
}

pub(crate) fn bidi_class(ch: char) -> BidiClass {
    let cp = ch as u32;
    if is_nsm(ch) {
        return BidiClass::NSM;
    }
    match ch {
        ' ' | '\t' | '\n' | '\r' => return BidiClass::WS,
        '0'..='9' => return BidiClass::EN,
        '+' | '-' | '\u{2212}' => return BidiClass::ES,
        '%' | '$' | '€' | '£' | '¥' | '₽' | '₩' | '#' | '°' | '٪' => return BidiClass::ET,
        ',' | '.' | ':' | '/' | '\u{00A0}' | '\u{060C}' => return BidiClass::CS,
        '\u{200E}' => return BidiClass::L,
        '\u{200F}' => return BidiClass::R,
        _ => {}
    }
    match cp {
        0x0660..=0x0669 | 0x066B..=0x066C => BidiClass::AN,
        0x06F0..=0x06F9 => BidiClass::EN,
        0x061B | 0x061F | 0xFD3E | 0xFD3F => BidiClass::ON,
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => {
            BidiClass::AL
        }
        0x0590..=0x05FF => BidiClass::R,
        // ASCII & common punctuation/symbols are neutral (ON).
        0x0021..=0x0040
        | 0x005B..=0x0060
        | 0x007B..=0x007E
        | 0x00A1..=0x00BF
        | 0x2000..=0x206F
        | 0x2190..=0x27BF
        | 0x3000..=0x303F
        | 0xFF01..=0xFF0F
        | 0xFF1A..=0xFF20
        | 0xFF3B..=0xFF40
        | 0xFF5B..=0xFF65 => BidiClass::ON,
        _ if ch.is_alphabetic() || ch.is_alphanumeric() => BidiClass::L,
        _ => BidiClass::ON,
    }
}

#[inline]
fn mirror_bracket(ch: char) -> char {
    match ch {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        '‹' => '›',
        '›' => '‹',
        _ => ch,
    }
}

/// Resolves UAX #9 paragraph direction (P2/P3) from `explicit_rtl` or the first
/// strong character in `classes`. Returns `1` for RTL, `0` for LTR.
fn paragraph_level(classes: &[BidiClass], explicit_rtl: Option<bool>) -> u8 {
    match explicit_rtl {
        Some(true) => 1,
        Some(false) => 0,
        None => {
            for &c in classes {
                match c {
                    BidiClass::R | BidiClass::AL => return 1,
                    BidiClass::L => return 0,
                    _ => {}
                }
            }
            0
        }
    }
}

/// Lightweight UAX #9 Weak (W1-W7), Neutral (N1-N2), and Implicit Level (I1-I2)
/// resolution. Returns one embedding level per input class.
pub(crate) fn resolve_levels(input_classes: &[BidiClass], explicit_rtl: Option<bool>) -> Vec<u8> {
    let n = input_classes.len();
    if n == 0 {
        return Vec::new();
    }
    let para_level = paragraph_level(input_classes, explicit_rtl);
    let para_dir = if para_level == 1 {
        BidiClass::R
    } else {
        BidiClass::L
    };
    let mut cls = input_classes.to_vec();

    // W1: NSM takes previous character's type (or paragraph direction at start).
    for i in 0..n {
        if cls[i] == BidiClass::NSM {
            cls[i] = if i == 0 { para_dir } else { cls[i - 1] };
        }
    }

    // W2: EN preceded by strong AL changes to AN.
    let mut last_strong = para_dir;
    for c in &mut cls {
        match *c {
            BidiClass::L | BidiClass::R | BidiClass::AL => last_strong = *c,
            BidiClass::EN if last_strong == BidiClass::AL => *c = BidiClass::AN,
            _ => {}
        }
    }

    // W3: Change all AL to R.
    for c in &mut cls {
        if *c == BidiClass::AL {
            *c = BidiClass::R;
        }
    }

    // W4: Single ES between EN and EN -> EN; single CS between EN/EN or AN/AN -> same.
    for i in 1..n.saturating_sub(1) {
        match cls[i] {
            BidiClass::ES if cls[i - 1] == BidiClass::EN && cls[i + 1] == BidiClass::EN => {
                cls[i] = BidiClass::EN;
            }
            BidiClass::CS if cls[i - 1] == BidiClass::EN && cls[i + 1] == BidiClass::EN => {
                cls[i] = BidiClass::EN;
            }
            BidiClass::CS if cls[i - 1] == BidiClass::AN && cls[i + 1] == BidiClass::AN => {
                cls[i] = BidiClass::AN;
            }
            _ => {}
        }
    }

    // W5: Sequences of ET adjacent to EN become EN.
    let mut i = 0;
    while i < n {
        if cls[i] == BidiClass::ET {
            let start = i;
            while i < n && cls[i] == BidiClass::ET {
                i += 1;
            }
            let left_en = start > 0 && cls[start - 1] == BidiClass::EN;
            let right_en = i < n && cls[i] == BidiClass::EN;
            if left_en || right_en {
                for item in &mut cls[start..i] {
                    *item = BidiClass::EN;
                }
            }
        } else {
            i += 1;
        }
    }

    // W6: Remaining ES, ET, CS become ON.
    for c in &mut cls {
        if matches!(*c, BidiClass::ES | BidiClass::ET | BidiClass::CS) {
            *c = BidiClass::ON;
        }
    }

    // W7: EN whose last strong type was L becomes L.
    let mut last_strong = para_dir;
    for c in &mut cls {
        match *c {
            BidiClass::L | BidiClass::R => last_strong = *c,
            BidiClass::EN if last_strong == BidiClass::L => *c = BidiClass::L,
            _ => {}
        }
    }

    // N1 & N2: Resolve neutrals (WS, ON).
    let strong_for_n1 = |c: BidiClass| -> Option<BidiClass> {
        match c {
            BidiClass::L => Some(BidiClass::L),
            BidiClass::R | BidiClass::EN | BidiClass::AN => Some(BidiClass::R),
            _ => None,
        }
    };
    let mut i = 0;
    while i < n {
        if matches!(cls[i], BidiClass::WS | BidiClass::ON) {
            let start = i;
            while i < n && matches!(cls[i], BidiClass::WS | BidiClass::ON) {
                i += 1;
            }
            let prev = if start > 0 {
                strong_for_n1(cls[start - 1]).unwrap_or(para_dir)
            } else {
                para_dir
            };
            let next = if i < n {
                strong_for_n1(cls[i]).unwrap_or(para_dir)
            } else {
                para_dir
            };
            let resolved = if prev == next { prev } else { para_dir };
            for item in &mut cls[start..i] {
                *item = resolved;
            }
        } else {
            i += 1;
        }
    }

    // I1 / I2: Implicit embedding levels.
    cls.into_iter()
        .map(|c| {
            if para_level == 0 {
                match c {
                    BidiClass::R => 1,
                    BidiClass::EN | BidiClass::AN => 2,
                    _ => 0,
                }
            } else {
                match c {
                    BidiClass::L | BidiClass::EN | BidiClass::AN => 2,
                    _ => 1,
                }
            }
        })
        .collect()
}

/// Resolves UAX #9 embedding levels for each Unicode scalar in `text`
/// (`0` = LTR base, `1` = RTL, `2` = LTR/numbers embedded in RTL).
pub fn resolve_bidi_levels(text: &str, explicit_rtl: Option<bool>) -> Vec<u8> {
    let classes: Vec<BidiClass> = text.chars().map(bidi_class).collect();
    resolve_levels(&classes, explicit_rtl)
}

/// Applies UAX #9 L2 visual reordering in-place on any slice paired with levels.
pub(crate) fn reorder_by_levels<T>(items: &mut [T], levels: &mut [u8]) {
    let n = items.len().min(levels.len());
    if n <= 1 {
        return;
    }
    let max_level = levels[..n].iter().copied().max().unwrap_or(0);
    if max_level == 0 {
        return;
    }
    let min_odd = levels[..n]
        .iter()
        .copied()
        .filter(|&l| l % 2 == 1)
        .min()
        .unwrap_or(1);
    let mut level = max_level;
    while level >= min_odd {
        let mut i = 0;
        while i < n {
            if levels[i] >= level {
                let start = i;
                while i < n && levels[i] >= level {
                    i += 1;
                }
                items[start..i].reverse();
                levels[start..i].reverse();
            } else {
                i += 1;
            }
        }
        if level == 0 {
            break;
        }
        level -= 1;
    }
}

/// Shapes Arabic contextually and reorders a single line (no embedded `\n`)
/// into visual Left-to-Right painting order while keeping combining marks
/// attached immediately after their base character.
fn shape_and_reorder_line(
    line: &[char],
    line_start: usize,
    explicit_rtl: Option<bool>,
    out: &mut Vec<VisualChar>,
) {
    if line.is_empty() {
        return;
    }
    let shaped = shape_arabic_logical(line, line_start);
    let orig_classes: Vec<BidiClass> = shaped.iter().map(|v| bidi_class(v.ch)).collect();
    let levels = resolve_levels(&orig_classes, explicit_rtl);

    // Group each base character with any following NSM combining marks so L2
    // reversal never moves a zero-width combining mark before its base glyph.
    let mut clusters: Vec<(usize, usize, u8)> = Vec::with_capacity(shaped.len());
    let mut i = 0;
    while i < shaped.len() {
        let start = i;
        let lvl = levels[i];
        i += 1;
        while i < shaped.len() && orig_classes[i] == BidiClass::NSM {
            i += 1;
        }
        clusters.push((start, i, lvl));
    }

    let mut cluster_levels: Vec<u8> = clusters.iter().map(|&(_, _, l)| l).collect();
    reorder_by_levels(&mut clusters, &mut cluster_levels);

    for (start, end, lvl) in clusters {
        let is_rtl = lvl % 2 == 1;
        for &(mut vc) in &shaped[start..end] {
            vc.rtl = is_rtl;
            if is_rtl {
                vc.ch = mirror_bracket(vc.ch);
            }
            out.push(vc);
        }
    }
}

/// Shapes Arabic text and produces visually ordered (Left-to-Right) `VisualChar`
/// items across lines, preserving `\n` paragraph boundaries and the invariant
/// `sum(v.count) == text.chars().count()`.
pub(crate) fn shape_and_reorder(text: &str, explicit_rtl: Option<bool>) -> Vec<VisualChar> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::with_capacity(chars.len());
    let mut line_start = 0;
    for i in 0..chars.len() {
        if chars[i] == '\n' {
            shape_and_reorder_line(&chars[line_start..i], line_start, explicit_rtl, &mut out);
            out.push(VisualChar {
                ch: '\n',
                source_ch: '\n',
                logical_start: i,
                count: 1,
                rtl: false,
            });
            line_start = i + 1;
        }
    }
    if line_start < chars.len() {
        shape_and_reorder_line(&chars[line_start..], line_start, explicit_rtl, &mut out);
    }
    out
}

/// Shapes Arabic contextual forms and mandatory Lam-Alef ligatures across lines without
/// applying UAX #9 bidirectional reordering or bracket mirroring (for `unicode-bidi: bidi-override`).
pub(crate) fn shape_visual_without_reorder(text: &str) -> Vec<VisualChar> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::with_capacity(chars.len());
    let mut line_start = 0;
    for i in 0..chars.len() {
        if chars[i] == '\n' {
            out.extend(shape_arabic_logical(&chars[line_start..i], line_start));
            out.push(VisualChar {
                ch: '\n',
                source_ch: '\n',
                logical_start: i,
                count: 1,
                rtl: false,
            });
            line_start = i + 1;
        }
    }
    if line_start < chars.len() {
        out.extend(shape_arabic_logical(&chars[line_start..], line_start));
    }
    out
}

/// Converts logical Arabic code points into contextual Presentation Forms-B (including
/// mandatory Lam-Alef ligatures) while preserving logical character order.
pub fn shape_arabic_logical_str(text: &str) -> String {
    if !needs_arabic_shaping(text) {
        return text.to_owned();
    }
    shape_visual_without_reorder(text)
        .into_iter()
        .map(|vc| vc.ch)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visual_string(text: &str, rtl: Option<bool>) -> String {
        shape_and_reorder(text, rtl).into_iter().map(|v| v.ch).collect()
    }

    #[test]
    fn arabic_contextual_shaping_and_lam_alef_ligatures() {
        // "العربية" -> ا(iso) ل(init) ع(med) ر(fin) ب(init) ي(med) ة(fin)
        let chars: Vec<char> = "العربية".chars().collect();
        let shaped = shape_arabic_logical(&chars, 0);
        let cps: Vec<u32> = shaped.iter().map(|v| v.ch as u32).collect();
        assert_eq!(cps, vec![0xFE8D, 0xFEDF, 0xFECC, 0xFEAE, 0xFE91, 0xFEF4, 0xFE94]);
        assert_eq!(shaped.iter().map(|v| v.count).sum::<usize>(), chars.len());

        // "الإعدادات" has Lam + Alef-with-Hamza-below (ل + إ -> ﻹ isolated, count=2)
        let settings: Vec<char> = "الإعدادات".chars().collect();
        let shaped = shape_arabic_logical(&settings, 0);
        assert!(shaped.iter().any(|v| v.ch == '\u{FEF9}' && v.count == 2));
        assert_eq!(shaped.iter().map(|v| v.count).sum::<usize>(), settings.len());

        // Connected Lam-Alef: "بلا" -> ب(init) + لا(final 0xFEFC, count=2)
        let bla: Vec<char> = "بلا".chars().collect();
        let shaped = shape_arabic_logical(&bla, 0);
        assert_eq!(
            shaped.iter().map(|v| (v.ch as u32, v.count)).collect::<Vec<_>>(),
            vec![(0xFE91, 1), (0xFEFC, 2)]
        );
    }

    #[test]
    fn bidi_reordering_preserves_ltr_runs_numbers_and_mirrors_brackets() {
        // Pure Arabic auto-detects RTL: first logical char appears rightmost.
        let vis = visual_string("العربية", None);
        assert_eq!(vis.chars().next(), Some('\u{FE94}')); // ة final on left
        assert_eq!(vis.chars().last(), Some('\u{FE8D}')); // ا iso on right

        // Mixed Arabic + Latin in RTL base: HTTP stays LTR on the left.
        let vis = visual_string("ذاكرة HTTP", None);
        assert!(vis.starts_with("HTTP "), "got {vis:?}");

        // Digits inside RTL stay LTR ("123", never "321").
        let vis = visual_string("إصدار 2026", None);
        assert!(vis.starts_with("2026 "), "got {vis:?}");

        // Pure LTR with embedded Arabic keeps LTR paragraph order.
        let vis = visual_string("Lang: العربية", None);
        assert!(vis.starts_with("Lang: "), "got {vis:?}");
        assert_eq!(vis.chars().last(), Some('\u{FE8D}'));

        // Parentheses around Arabic text in RTL get mirrored cleanly.
        let vis = visual_string("(عربي)", Some(true));
        assert!(vis.starts_with('(') && vis.ends_with(')'), "got {vis:?}");

        // Count sum invariant holds even with Lam-Alef ligatures.
        let items = shape_and_reorder("الإعدادات 100%", Some(true));
        assert_eq!(
            items.iter().map(|v| v.count).sum::<usize>(),
            "الإعدادات 100%".chars().count()
        );
    }
}
