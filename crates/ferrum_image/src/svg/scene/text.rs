//! Built-in pure-Rust SVG `<text>` and `<tspan>` renderer.
//!
//! Uses a compact 5x7 bitmap glyph table covering printable ASCII (plus Latin-1
//! accent fallback and basic Cyrillic glyphs) rasterized via inverse-transformed
//! 2x2 supersampling so arbitrary `viewBox`, transforms, `font-size`, `text-anchor`,
//! `dominant-baseline`, `fill` (solid or gradient), and `opacity` work cleanly.

use super::*;

const FONT_5X7: [[u8; 7]; 95] = [
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], // ' ' (0x20)
    [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04], // '!'
    [0x0A, 0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00], // '"'
    [0x0A, 0x0A, 0x1F, 0x0A, 0x1F, 0x0A, 0x0A], // '#'
    [0x04, 0x0F, 0x14, 0x0E, 0x05, 0x1E, 0x04], // '$'
    [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03], // '%'
    [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D], // '&'
    [0x04, 0x04, 0x08, 0x00, 0x00, 0x00, 0x00], // '\''
    [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02], // '('
    [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08], // ')'
    [0x00, 0x04, 0x15, 0x0E, 0x15, 0x04, 0x00], // '*'
    [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00], // '+'
    [0x00, 0x00, 0x00, 0x00, 0x04, 0x04, 0x08], // ','
    [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00], // '-'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C], // '.'
    [0x01, 0x01, 0x02, 0x04, 0x08, 0x10, 0x10], // '/'
    [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E], // '0' (0x30)
    [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E], // '1'
    [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F], // '2'
    [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E], // '3'
    [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02], // '4'
    [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E], // '5'
    [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E], // '6'
    [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08], // '7'
    [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E], // '8'
    [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C], // '9'
    [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00], // ':' (0x3A)
    [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x04, 0x08], // ';'
    [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02], // '<'
    [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00], // '='
    [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08], // '>'
    [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04], // '?'
    [0x0E, 0x11, 0x17, 0x15, 0x17, 0x10, 0x0E], // '@'
    [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11], // 'A' (0x41)
    [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E], // 'B'
    [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E], // 'C'
    [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C], // 'D'
    [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F], // 'E'
    [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10], // 'F'
    [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F], // 'G'
    [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11], // 'H'
    [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E], // 'I'
    [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C], // 'J'
    [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11], // 'K'
    [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F], // 'L'
    [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11], // 'M'
    [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11], // 'N'
    [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E], // 'O'
    [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10], // 'P'
    [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D], // 'Q'
    [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11], // 'R'
    [0x0E, 0x11, 0x10, 0x0E, 0x01, 0x11, 0x0E], // 'S'
    [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04], // 'T'
    [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E], // 'U'
    [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04], // 'V'
    [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11], // 'W'
    [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11], // 'X'
    [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04], // 'Y'
    [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F], // 'Z'
    [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E], // '[' (0x5B)
    [0x10, 0x10, 0x08, 0x04, 0x02, 0x01, 0x01], // '\\'
    [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E], // ']'
    [0x04, 0x0A, 0x11, 0x00, 0x00, 0x00, 0x00], // '^'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F], // '_'
    [0x08, 0x04, 0x02, 0x00, 0x00, 0x00, 0x00], // '`'
    [0x00, 0x00, 0x0E, 0x01, 0x0F, 0x11, 0x0F], // 'a' (0x61)
    [0x10, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x1E], // 'b'
    [0x00, 0x00, 0x0E, 0x11, 0x10, 0x11, 0x0E], // 'c'
    [0x01, 0x01, 0x0F, 0x11, 0x11, 0x11, 0x0F], // 'd'
    [0x00, 0x00, 0x0E, 0x11, 0x1F, 0x10, 0x0E], // 'e'
    [0x06, 0x08, 0x1E, 0x08, 0x08, 0x08, 0x08], // 'f'
    [0x00, 0x00, 0x0F, 0x11, 0x0F, 0x01, 0x0E], // 'g'
    [0x10, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x11], // 'h'
    [0x04, 0x00, 0x0C, 0x04, 0x04, 0x04, 0x0E], // 'i'
    [0x02, 0x00, 0x06, 0x02, 0x02, 0x12, 0x0C], // 'j'
    [0x10, 0x10, 0x12, 0x14, 0x18, 0x14, 0x12], // 'k'
    [0x0C, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E], // 'l'
    [0x00, 0x00, 0x1A, 0x15, 0x15, 0x11, 0x11], // 'm'
    [0x00, 0x00, 0x1E, 0x11, 0x11, 0x11, 0x11], // 'n'
    [0x00, 0x00, 0x0E, 0x11, 0x11, 0x11, 0x0E], // 'o'
    [0x00, 0x00, 0x1E, 0x11, 0x1E, 0x10, 0x10], // 'p'
    [0x00, 0x00, 0x0F, 0x11, 0x0F, 0x01, 0x01], // 'q'
    [0x00, 0x00, 0x16, 0x19, 0x10, 0x10, 0x10], // 'r'
    [0x00, 0x00, 0x0F, 0x10, 0x0E, 0x01, 0x1E], // 's'
    [0x08, 0x08, 0x1E, 0x08, 0x08, 0x09, 0x06], // 't'
    [0x00, 0x00, 0x11, 0x11, 0x11, 0x13, 0x0D], // 'u'
    [0x00, 0x00, 0x11, 0x11, 0x11, 0x0A, 0x04], // 'v'
    [0x00, 0x00, 0x11, 0x11, 0x15, 0x15, 0x0A], // 'w'
    [0x00, 0x00, 0x11, 0x0A, 0x04, 0x0A, 0x11], // 'x'
    [0x00, 0x00, 0x11, 0x11, 0x0F, 0x01, 0x0E], // 'y'
    [0x00, 0x00, 0x1F, 0x02, 0x04, 0x08, 0x1F], // 'z'
    [0x02, 0x04, 0x04, 0x08, 0x04, 0x04, 0x02], // '{' (0x7B)
    [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04], // '|'
    [0x08, 0x04, 0x04, 0x02, 0x04, 0x04, 0x08], // '}'
    [0x00, 0x00, 0x08, 0x15, 0x02, 0x00, 0x00], // '~'
];

const FALLBACK_GLYPH: [u8; 7] = [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1F];

fn glyph_for_char(ch: char) -> [u8; 7] {
    let cp = ch as u32;
    if (0x20..=0x7E).contains(&cp) {
        return FONT_5X7[(cp - 0x20) as usize];
    }
    // Map common Latin-1 accented & typographic characters to ASCII equivalents.
    let mapped = match ch {
        '\u{00A0}' => ' ',
        '\u{2013}' | '\u{2014}' | '\u{2212}' => '-',
        '\u{2018}' | '\u{2019}' => '\'',
        '\u{201C}' | '\u{201D}' => '"',
        '\u{2022}' | '\u{00B7}' => '.',
        'À'..='Å' => 'A',
        'Ç' => 'C',
        'È'..='Ë' => 'E',
        'Ì'..='Ï' => 'I',
        'Ñ' => 'N',
        'Ò'..='Ö' | 'Ø' => 'O',
        'Ù'..='Ü' => 'U',
        'Ý' => 'Y',
        'à'..='å' => 'a',
        'ç' => 'c',
        'è'..='ë' => 'e',
        'ì'..='ï' => 'i',
        'ñ' => 'n',
        'ò'..='ö' | 'ø' => 'o',
        'ù'..='ü' => 'u',
        'ý' | 'ÿ' => 'y',
        // Visually identical Cyrillic -> Latin homoglyphs + distinct Cyrillic below.
        'А' => 'A',
        'В' => 'B',
        'Е' | 'Ё' => 'E',
        'К' => 'K',
        'М' => 'M',
        'Н' => 'H',
        'О' => 'O',
        'Р' => 'P',
        'С' => 'C',
        'Т' => 'T',
        'Х' => 'X',
        'а' => 'a',
        'е' | 'ё' => 'e',
        'о' => 'o',
        'р' => 'p',
        'с' => 'c',
        'у' => 'y',
        'х' => 'x',
        _ => '\0',
    };
    if mapped != '\0' {
        return FONT_5X7[(mapped as u32 - 0x20) as usize];
    }
    // Additional common Cyrillic uppercase/lowercase glyphs.
    match ch {
        'Б' | 'б' => [0x1F, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x1E],
        'Г' | 'г' => [0x1F, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10],
        'Д' | 'д' => [0x06, 0x0A, 0x0A, 0x0A, 0x0A, 0x1F, 0x11],
        'Ж' | 'ж' => [0x15, 0x15, 0x0E, 0x04, 0x0E, 0x15, 0x15],
        'З' | 'з' => [0x0E, 0x11, 0x01, 0x06, 0x01, 0x11, 0x0E],
        'И' | 'и' | 'Й' | 'й' => [0x11, 0x11, 0x13, 0x15, 0x19, 0x11, 0x11],
        'Л' | 'л' => [0x07, 0x09, 0x09, 0x09, 0x09, 0x09, 0x11],
        'П' | 'п' => [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11],
        'У' => [0x11, 0x11, 0x11, 0x0F, 0x01, 0x11, 0x0E],
        'Ф' | 'ф' => [0x04, 0x0E, 0x15, 0x15, 0x15, 0x0E, 0x04],
        'Ц' | 'ц' => [0x12, 0x12, 0x12, 0x12, 0x12, 0x1F, 0x01],
        'Ч' | 'ч' => [0x11, 0x11, 0x11, 0x0F, 0x01, 0x01, 0x01],
        'Ш' | 'ш' | 'Щ' | 'щ' => [0x15, 0x15, 0x15, 0x15, 0x15, 0x15, 0x1F],
        'Ы' | 'ы' => [0x11, 0x11, 0x1D, 0x13, 0x13, 0x13, 0x1D],
        'Ь' | 'ь' | 'Ъ' | 'ъ' => [0x10, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x1E],
        'Э' | 'э' => [0x0E, 0x11, 0x01, 0x07, 0x01, 0x11, 0x0E],
        'Ю' | 'ю' => [0x16, 0x19, 0x19, 0x1F, 0x19, 0x19, 0x16],
        'Я' | 'я' => [0x0F, 0x11, 0x11, 0x0F, 0x05, 0x09, 0x11],
        'в' => [0x00, 0x00, 0x1E, 0x11, 0x1E, 0x11, 0x1E],
        'к' => [0x00, 0x00, 0x12, 0x14, 0x18, 0x14, 0x12],
        'м' => [0x00, 0x00, 0x11, 0x1B, 0x15, 0x11, 0x11],
        'н' => [0x00, 0x00, 0x11, 0x11, 0x1F, 0x11, 0x11],
        'т' => [0x00, 0x00, 0x1F, 0x04, 0x04, 0x04, 0x04],
        _ => FALLBACK_GLYPH,
    }
}

fn is_descender(ch: char) -> bool {
    matches!(ch, 'g' | 'j' | 'p' | 'q' | 'y')
}

fn first_length(e: &Element, key: &str, basis: f32) -> Option<f32> {
    let raw = e.attr(key)?;
    let token = raw
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .find(|t| !t.is_empty())?;
    size(token, basis)
}

struct TextSpan {
    dom_id: Option<ferrum_html::NodeId>,
    text: String,
    style: SvgStyle,
    opacity: f32,
    abs_x: Option<f32>,
    abs_y: Option<f32>,
    dx: f32,
    dy: f32,
}

fn normalize_ws(s: &str, preserve: bool, prev_space: &mut bool) -> String {
    if preserve {
        return s.replace(['\r', '\n', '\t'], " ");
    }
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(ch, ' ' | '\t' | '\r' | '\n') {
            if !*prev_space {
                out.push(' ');
                *prev_space = true;
            }
        } else {
            out.push(ch);
            *prev_space = false;
        }
    }
    out
}

impl Scene {
    fn collect_and_chunk_text(
        &self,
        id: usize,
        state: &SvgStyle,
        filter_invisible: bool,
        b: &mut Budget,
    ) -> Option<(Vec<TextSpan>, Vec<(f32, f32, u8, Vec<usize>)>)> {
        let root = &self.nodes[id];
        let (vw, vh) = state.viewport;
        let preserve = root.attr("xml:space") == Some("preserve");

        let mut spans = Vec::new();
        let mut prev_space = true; // Trim leading whitespace on <text> unless preserve
        self.collect_text_spans(
            id,
            state,
            1.0,
            preserve,
            filter_invisible,
            &mut prev_space,
            &mut spans,
            b,
            0,
        );
        if !preserve {
            // Trim trailing space on last non-empty span.
            for span in spans.iter_mut().rev() {
                if !span.text.is_empty() {
                    if span.text.ends_with(' ') {
                        span.text.pop();
                    }
                    break;
                }
            }
        }
        if spans.is_empty() {
            return None;
        }

        let start_x = first_length(root, "x", vw).unwrap_or(0.)
            + first_length(root, "dx", vw).unwrap_or(0.);
        let start_y = first_length(root, "y", vh).unwrap_or(0.)
            + first_length(root, "dy", vh).unwrap_or(0.);

        // Split spans into chunks whenever a span specifies an explicit x or y.
        let mut chunks: Vec<(f32, f32, u8, Vec<usize>)> = Vec::new();
        let mut cur_x = start_x;
        let mut cur_y = start_y;
        for (idx, span) in spans.iter().enumerate() {
            let starts_chunk = idx == 0 || span.abs_x.is_some() || span.abs_y.is_some();
            if starts_chunk {
                if let Some(ax) = span.abs_x {
                    cur_x = ax;
                }
                if let Some(ay) = span.abs_y {
                    cur_y = ay;
                }
                chunks.push((cur_x, cur_y, span.style.text_anchor, vec![idx]));
            } else if let Some(last) = chunks.last_mut() {
                last.3.push(idx);
            }
        }
        Some((spans, chunks))
    }

    pub(super) fn text(
        &self,
        id: usize,
        state: &SvgStyle,
        dst: &mut RgbaImage,
        b: &mut Budget,
        clip: bool,
    ) {
        let Some((spans, chunks)) = self.collect_and_chunk_text(id, state, true, b) else {
            return;
        };

        // Compute approximate text bounds in local user space for gradient fills.
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;

        struct PositionedGlyph {
            ch: char,
            gx: f32,
            gy: f32,
            gw: f32,
            gh: f32,
            span_idx: usize,
        }
        let mut glyphs: Vec<PositionedGlyph> = Vec::new();

        for (chunk_x, chunk_y, anchor, indices) in chunks {
            let mut chunk_width = 0.0f32;
            for &si in &indices {
                let sp = &spans[si];
                let adv = sp.style.font_size * 0.62;
                chunk_width += sp.dx + (sp.text.chars().count() as f32) * adv;
            }
            let anchor_shift = match anchor {
                1 => -chunk_width * 0.5,
                2 => -chunk_width,
                _ => 0.0,
            };
            let mut pen_x = chunk_x + anchor_shift;
            let mut pen_y = chunk_y;

            for si in indices {
                let sp = &spans[si];
                pen_x += sp.dx;
                pen_y += sp.dy;
                let fs = sp.style.font_size;
                let gw = fs * 0.56;
                let gh = fs * 0.72;
                let adv = fs * 0.62;
                let base_gy = match sp.style.dominant_baseline {
                    1 => pen_y - gh * 0.5,
                    2 => pen_y,
                    3 => pen_y - gh * 0.62,
                    _ => pen_y - gh,
                };
                for ch in sp.text.chars() {
                    if glyphs.len() >= 4096 {
                        break;
                    }
                    if ch != ' ' {
                        let desc = if is_descender(ch) { gh * (1.5 / 7.0) } else { 0.0 };
                        let gy = base_gy + desc;
                        min_x = min_x.min(pen_x);
                        min_y = min_y.min(gy);
                        max_x = max_x.max(pen_x + gw);
                        max_y = max_y.max(gy + gh);
                        glyphs.push(PositionedGlyph {
                            ch,
                            gx: pen_x,
                            gy,
                            gw,
                            gh,
                            span_idx: si,
                        });
                    }
                    pen_x += adv;
                }
            }
        }

        if glyphs.is_empty() {
            return;
        }
        let text_bounds = [min_x, min_y, (max_x - min_x).max(1.), (max_y - min_y).max(1.)];

        // Resolve paint per span once.
        let mut span_brushes: Vec<Option<paint::Brush>> = Vec::with_capacity(spans.len());
        for sp in &spans {
            if !clip {
                span_brushes.push(self.gradient(
                    sp.style.fill_link.as_deref(),
                    &sp.style,
                    text_bounds,
                    b,
                ));
            } else {
                span_brushes.push(None);
            }
        }

        for g in glyphs {
            let sp = &spans[g.span_idx];
            if sp.opacity <= 0.0 || (!clip && sp.style.fill_alpha <= 0.0) {
                continue;
            }
            let brush = span_brushes[g.span_idx].as_ref();
            let solid = if clip {
                Some([255, 255, 255, 255])
            } else if brush.is_some() {
                None
            } else {
                let Some(c) = sp.style.fill.filter(|c| c[3] > 0) else {
                    continue;
                };
                Some(apply_alpha(c, sp.style.fill_alpha))
            };

            let xf = sp.style.transform;
            let Some(inv) = xf.inverse() else {
                continue;
            };
            let corners = [
                xf.apply(g.gx, g.gy),
                xf.apply(g.gx + g.gw, g.gy),
                xf.apply(g.gx + g.gw, g.gy + g.gh),
                xf.apply(g.gx, g.gy + g.gh),
            ];
            if corners.iter().any(|&(cx, cy)| !cx.is_finite() || !cy.is_finite()) {
                continue;
            }
            let cmin_x = corners.iter().fold(f32::INFINITY, |a, &(x, _)| a.min(x));
            let cmin_y = corners.iter().fold(f32::INFINITY, |a, &(_, y)| a.min(y));
            let cmax_x = corners
                .iter()
                .fold(f32::NEG_INFINITY, |a, &(x, _)| a.max(x));
            let cmax_y = corners
                .iter()
                .fold(f32::NEG_INFINITY, |a, &(_, y)| a.max(y));

            let x0 = (cmin_x.floor() as i32).max(0);
            let y0 = (cmin_y.floor() as i32).max(0);
            let x1 = (cmax_x.ceil() as i32).min(dst.width as i32);
            let y1 = (cmax_y.ceil() as i32).min(dst.height as i32);
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            let cost = ((x1 - x0) as usize).saturating_mul((y1 - y0) as usize);
            if !b.spend(cost) {
                return;
            }

            let bitmap = glyph_for_char(g.ch);
            let inv_gw = 1.0 / g.gw.max(1e-6);
            let inv_gh = 1.0 / g.gh.max(1e-6);
            let span_op = if clip { 1.0 } else { sp.opacity };

            for iy in y0..y1 {
                for ix in x0..x1 {
                    let mut hits = 0u32;
                    for &(ox, oy) in &[(0.25f32, 0.25f32), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)]
                    {
                        let (lx, ly) = inv.apply(ix as f32 + ox, iy as f32 + oy);
                        let u = (lx - g.gx) * inv_gw;
                        let v = (ly - g.gy) * inv_gh;
                        if (0.0..1.0).contains(&u) && (0.0..1.0).contains(&v) {
                            let col = ((u * 5.0) as usize).min(4);
                            let row = ((v * 7.0) as usize).min(6);
                            if (bitmap[row] & (1u8 << (4 - col))) != 0 {
                                hits += 1;
                            }
                        }
                    }
                    if hits > 0 {
                        let cov = (hits as f32) * 0.25 * span_op;
                        let col = if let Some(c) = solid {
                            c
                        } else if let Some(br) = brush {
                            apply_alpha(
                                br.sample(ix as f32 + 0.5, iy as f32 + 0.5),
                                sp.style.fill_alpha,
                            )
                        } else {
                            continue;
                        };
                        blend_pixel(dst, ix, iy, col, cov);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_text_spans(
        &self,
        id: usize,
        parent: &SvgStyle,
        parent_opacity: f32,
        preserve: bool,
        filter_invisible: bool,
        prev_space: &mut bool,
        out: &mut Vec<TextSpan>,
        b: &mut Budget,
        depth: usize,
    ) {
        if depth > 16 || b.commands == 0 {
            return;
        }
        let (vw, vh) = parent.viewport;
        for child_id in self.children(id) {
            if b.commands == 0 {
                break;
            }
            let child = &self.nodes[child_id];
            if child.name == "#text" {
                let text = normalize_ws(&child.text, preserve, prev_space);
                if !text.is_empty() {
                    out.push(TextSpan {
                        dom_id: self.nodes[id].dom_id,
                        text,
                        style: parent.clone(),
                        opacity: parent_opacity,
                        abs_x: None,
                        abs_y: None,
                        dx: 0.0,
                        dy: 0.0,
                    });
                }
            } else if child.name == "tspan" || child.name == "a" {
                b.commands -= 1;
                if filter_invisible {
                    if child.css.hidden || hit::is_display_none(child) {
                        continue;
                    }
                } else if hit::is_display_none(child) {
                    continue;
                }
                let is_contents = hit::is_display_contents(child);
                let mut child_style = apply_style_attrs(parent, &child.attrs, &child.css);
                let op = if is_contents {
                    parent_opacity
                } else {
                    (parent_opacity * child_style.opacity).clamp(0.0, 1.0)
                };
                child_style.opacity = 1.0;
                if filter_invisible && op <= 0.0 {
                    continue;
                }
                let child_preserve = match child.attr("xml:space") {
                    Some("preserve") => true,
                    Some("default") => false,
                    _ => preserve,
                };
                let (abs_x, abs_y, dx, dy) = if is_contents {
                    (None, None, 0.0, 0.0)
                } else {
                    (
                        first_length(child, "x", vw),
                        first_length(child, "y", vh),
                        first_length(child, "dx", vw).unwrap_or(0.0),
                        first_length(child, "dy", vh).unwrap_or(0.0),
                    )
                };
                let before_len = out.len();
                self.collect_text_spans(
                    child_id,
                    &child_style,
                    op,
                    child_preserve,
                    filter_invisible,
                    prev_space,
                    out,
                    b,
                    depth + 1,
                );
                if let Some(first) = out.get_mut(before_len) {
                    if first.abs_x.is_none() {
                        first.abs_x = abs_x;
                    }
                    if first.abs_y.is_none() {
                        first.abs_y = abs_y;
                    }
                    first.dx += dx;
                    first.dy += dy;
                }
            }
        }
    }

    pub(super) fn text_char_positions(
        &self,
        text_id: usize,
        state: &SvgStyle,
        doc: &ferrum_html::Document,
        target: ferrum_html::NodeId,
        b: &mut Budget,
    ) -> Vec<(f32, f32)> {
        let Some((spans, chunks)) = self.collect_and_chunk_text(text_id, state, false, b) else {
            return Vec::new();
        };
        let is_in_target = |span_dom: Option<ferrum_html::NodeId>| -> bool {
            let Some(mut cur) = span_dom else {
                return false;
            };
            for _ in 0..64 {
                if cur == target {
                    return true;
                }
                let Some(parent) = doc.nodes.get(cur.0).and_then(|n| n.parent) else {
                    break;
                };
                cur = parent;
            }
            false
        };
        let mut positions = Vec::new();
        for (chunk_x, chunk_y, anchor, indices) in chunks {
            let mut chunk_width = 0.0f32;
            for &si in &indices {
                let sp = &spans[si];
                let adv = sp.style.font_size * 0.62;
                chunk_width += sp.dx + (sp.text.chars().count() as f32) * adv;
            }
            let anchor_shift = match anchor {
                1 => -chunk_width * 0.5,
                2 => -chunk_width,
                _ => 0.0,
            };
            let mut pen_x = chunk_x + anchor_shift;
            let mut pen_y = chunk_y;
            for si in indices {
                let sp = &spans[si];
                pen_x += sp.dx;
                pen_y += sp.dy;
                let adv = sp.style.font_size * 0.62;
                let belongs = is_in_target(sp.dom_id);
                for ch in sp.text.chars() {
                    if belongs {
                        for _ in 0..ch.len_utf16() {
                            positions.push((pen_x, pen_y));
                        }
                    }
                    pen_x += adv;
                }
            }
        }
        positions
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn hit_test_text(
        &self,
        id: usize,
        state: &SvgStyle,
        px: f32,
        py: f32,
        b: &mut Budget,
        clip_mode: bool,
        mut out: Option<&mut Vec<ferrum_html::NodeId>>,
    ) -> Option<hit::SvgHit> {
        let root = &self.nodes[id];
        let Some((spans, chunks)) = self.collect_and_chunk_text(id, state, clip_mode, b) else {
            return None;
        };

        let mut hit: Option<hit::SvgHit> = None;
        let mut span_hits: Vec<ferrum_html::NodeId> = Vec::new();
        for (chunk_x, chunk_y, anchor, indices) in chunks {
            let mut chunk_width = 0.0f32;
            for &si in &indices {
                let sp = &spans[si];
                let adv = sp.style.font_size * 0.62;
                chunk_width += sp.dx + (sp.text.chars().count() as f32) * adv;
            }
            let anchor_shift = match anchor {
                1 => -chunk_width * 0.5,
                2 => -chunk_width,
                _ => 0.0,
            };
            let mut pen_x = chunk_x + anchor_shift;
            let mut pen_y = chunk_y;

            for si in indices {
                let sp = &spans[si];
                pen_x += sp.dx;
                pen_y += sp.dy;
                let fs = sp.style.font_size;
                let gw = fs * 0.56;
                let gh = fs * 0.72;
                let adv = fs * 0.62;
                let base_gy = match sp.style.dominant_baseline {
                    1 => pen_y - gh * 0.5,
                    2 => pen_y,
                    3 => pen_y - gh * 0.62,
                    _ => pen_y - gh,
                };
                let span_w = (sp.text.chars().count() as f32) * adv;
                if clip_mode {
                    if span_w > 0.0
                        && let Some(inv) = sp.style.transform.inverse()
                    {
                        let (ux, uy) = inv.apply(px, py);
                        let inv_gw = 1.0 / gw.max(1e-6);
                        let inv_gh = 1.0 / gh.max(1e-6);
                        let mut gx = pen_x;
                        for ch in sp.text.chars() {
                            if ch != ' ' {
                                let desc = if is_descender(ch) { gh * (1.5 / 7.0) } else { 0.0 };
                                let gy = base_gy + desc;
                                let u = (ux - gx) * inv_gw;
                                let v = (uy - gy) * inv_gh;
                                if (0.0..1.0).contains(&u) && (0.0..1.0).contains(&v) {
                                    let bitmap = glyph_for_char(ch);
                                    let col = ((u * 5.0) as usize).min(4);
                                    let row = ((v * 7.0) as usize).min(6);
                                    if (bitmap[row] & (1u8 << (4 - col))) != 0 {
                                        return Some(hit::SvgHit::Geometry);
                                    }
                                }
                            }
                            gx += adv;
                        }
                    }
                    pen_x += span_w;
                    continue;
                }
                let desc_pad = gh * (1.5 / 7.0);
                let has_fill = sp.style.fill.is_some() || sp.style.fill_link.is_some();
                let has_stroke = sp.style.stroke_width > 0.0
                    && (sp.style.stroke.is_some() || sp.style.stroke_link.is_some());
                let can_hit = match sp.style.pointer_events {
                    PointerEvents::None => false,
                    PointerEvents::VisiblePainted => sp.style.visible && (has_fill || has_stroke),
                    PointerEvents::Painted => has_fill || has_stroke,
                    PointerEvents::VisibleFill
                    | PointerEvents::VisibleStroke
                    | PointerEvents::Visible => sp.style.visible,
                    PointerEvents::Fill | PointerEvents::Stroke | PointerEvents::All => true,
                };
                if can_hit
                    && span_w > 0.0
                    && let Some(inv) = sp.style.transform.inverse()
                {
                    let (ux, uy) = inv.apply(px, py);
                    if ux >= pen_x
                        && ux <= pen_x + span_w
                        && uy >= base_gy
                        && uy <= base_gy + gh + desc_pad
                    {
                        let resolved = sp.dom_id.or(root.dom_id);
                        if out.is_some()
                            && let Some(nid) = resolved
                        {
                            span_hits.push(nid);
                        }
                        hit = Some(resolved.map_or(hit::SvgHit::Geometry, hit::SvgHit::Dom));
                    }
                }
                pen_x += span_w;
            }
        }
        if let Some(vec) = out.as_deref_mut() {
            for nid in span_hits.into_iter().rev() {
                vec.push(nid);
            }
        }
        hit
    }
}
