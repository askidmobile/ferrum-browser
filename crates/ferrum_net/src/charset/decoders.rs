//! Streaming decoders for WHATWG legacy multi-byte and single-byte encodings.
//! Every decoder handles arbitrary byte chunk boundaries, `fatal` error mode,
//! ASCII byte prepend on invalid multi-byte trails, and full state reset.
use super::{InvalidEncoding, tables};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum IsoState {
    #[default]
    Ascii,
    Roman,
    Katakana,
    LeadByte,
    TrailByte,
    EscapeStart,
    Escape,
}

#[derive(Debug, Clone, Default)]
pub(super) struct LegacyState {
    pub lead: u8,
    pub second: u8,
    pub third: u8,
    pub jis0212: bool,
    pub replacement_done: bool,
    iso_state: IsoState,
    iso_out: IsoState,
    iso_output_flag: bool,
}

impl LegacyState {
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[inline]
fn emit_err(out: &mut String, fatal: bool) -> Result<(), InvalidEncoding> {
    if fatal {
        Err(InvalidEncoding)
    } else {
        out.push(char::REPLACEMENT_CHARACTER);
        Ok(())
    }
}

pub(super) fn decode_single_byte(
    table_idx: usize,
    bytes: &[u8],
    fatal: bool,
    out: &mut String,
) -> Result<(), InvalidEncoding> {
    for &b in bytes {
        if b < 0x80 {
            out.push(b as char);
        } else if let Some(c) = tables::single_byte(table_idx, b) {
            out.push(c);
        } else {
            emit_err(out, fatal)?;
        }
    }
    Ok(())
}

pub(super) fn decode_user_defined(bytes: &[u8], out: &mut String) {
    for &b in bytes {
        if b < 0x80 {
            out.push(b as char);
        } else {
            out.push(char::from_u32(0xF780 + u32::from(b - 0x80)).unwrap());
        }
    }
}

pub(super) fn decode_replacement(
    state: &mut LegacyState,
    bytes: &[u8],
    fatal: bool,
    out: &mut String,
) -> Result<(), InvalidEncoding> {
    if !bytes.is_empty() && !state.replacement_done {
        state.replacement_done = true;
        emit_err(out, fatal)?;
    }
    Ok(())
}

/// WHATWG Encoding Standard §12.3.1: Shift_JIS decoder.
pub(super) fn decode_shift_jis(
    state: &mut LegacyState,
    bytes: &[u8],
    stream: bool,
    fatal: bool,
    out: &mut String,
) -> Result<(), InvalidEncoding> {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        i += 1;
        if state.lead != 0 {
            let lead = std::mem::take(&mut state.lead);
            let offset: u8 = if b < 0x7F { 0x40 } else { 0x41 };
            let lead_offset: u8 = if lead < 0xA0 { 0x81 } else { 0xC1 };
            let mut pointer = None;
            if (0x40..=0x7E).contains(&b) || (0x80..=0xFC).contains(&b) {
                pointer = Some(usize::from(lead - lead_offset) * 188 + usize::from(b - offset));
            }
            if let Some(p) = pointer {
                if (8836..=10715).contains(&p) {
                    out.push(char::from_u32((0xE000 - 8836 + p) as u32).unwrap());
                    continue;
                }
                if let Some(c) = tables::jis0208(p) {
                    out.push(c);
                    continue;
                }
            }
            if b <= 0x7F {
                i -= 1; // Prepend ASCII byte back to the stream.
            }
            emit_err(out, fatal)?;
            continue;
        }
        if b <= 0x80 {
            out.push(b as char);
        } else if (0xA1..=0xDF).contains(&b) {
            out.push(char::from_u32(0xFF61 - 0xA1 + u32::from(b)).unwrap());
        } else if (0x81..=0x9F).contains(&b) || (0xE0..=0xFC).contains(&b) {
            state.lead = b;
        } else {
            emit_err(out, fatal)?;
        }
    }
    if !stream && state.lead != 0 {
        state.lead = 0;
        emit_err(out, fatal)?;
    }
    Ok(())
}

/// WHATWG Encoding Standard §12.1.1: EUC-JP decoder.
pub(super) fn decode_euc_jp(
    state: &mut LegacyState,
    bytes: &[u8],
    stream: bool,
    fatal: bool,
    out: &mut String,
) -> Result<(), InvalidEncoding> {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        i += 1;
        if state.lead == 0x8E && (0xA1..=0xDF).contains(&b) {
            state.lead = 0;
            out.push(char::from_u32(0xFF61 - 0xA1 + u32::from(b)).unwrap());
            continue;
        }
        if state.lead == 0x8F && (0xA1..=0xFE).contains(&b) {
            state.jis0212 = true;
            state.lead = b;
            continue;
        }
        if state.lead != 0 {
            let lead = std::mem::take(&mut state.lead);
            let jis0212 = std::mem::take(&mut state.jis0212);
            let mut ch = None;
            if (0xA1..=0xFE).contains(&lead) && (0xA1..=0xFE).contains(&b) {
                let p = usize::from(lead - 0xA1) * 94 + usize::from(b - 0xA1);
                ch = if jis0212 {
                    tables::jis0212(p)
                } else {
                    tables::jis0208(p)
                };
            }
            if let Some(c) = ch {
                out.push(c);
                continue;
            }
            if b <= 0x7F {
                i -= 1;
            }
            emit_err(out, fatal)?;
            continue;
        }
        if b <= 0x7F {
            out.push(b as char);
        } else if b == 0x8E || b == 0x8F || (0xA1..=0xFE).contains(&b) {
            state.lead = b;
        } else {
            emit_err(out, fatal)?;
        }
    }
    if !stream && state.lead != 0 {
        state.lead = 0;
        state.jis0212 = false;
        emit_err(out, fatal)?;
    }
    Ok(())
}

/// WHATWG Encoding Standard §12.2.1: ISO-2022-JP decoder.
pub(super) fn decode_iso_2022_jp(
    state: &mut LegacyState,
    bytes: &[u8],
    stream: bool,
    fatal: bool,
    out: &mut String,
) -> Result<(), InvalidEncoding> {
    let mut queue: Vec<u8> = bytes.to_vec();
    let mut i = 0usize;
    let push_front = |q: &mut Vec<u8>, pos: &mut usize, items: &[u8]| {
        if *pos >= items.len() {
            *pos -= items.len();
            q[*pos..*pos + items.len()].copy_from_slice(items);
        } else {
            let mut next = Vec::with_capacity(items.len() + q.len() - *pos);
            next.extend_from_slice(items);
            next.extend_from_slice(&q[*pos..]);
            *q = next;
            *pos = 0;
        }
    };
    while i < queue.len() {
        let b = queue[i];
        i += 1;
        match state.iso_state {
            IsoState::Ascii => match b {
                0x1B => state.iso_state = IsoState::EscapeStart,
                0x00..=0x7F if b != 0x0E && b != 0x0F && b != 0x1B => {
                    state.iso_output_flag = false;
                    out.push(b as char);
                }
                _ => {
                    state.iso_output_flag = false;
                    emit_err(out, fatal)?;
                }
            },
            IsoState::Roman => match b {
                0x1B => state.iso_state = IsoState::EscapeStart,
                0x5C => {
                    state.iso_output_flag = false;
                    out.push('\u{00A5}');
                }
                0x7E => {
                    state.iso_output_flag = false;
                    out.push('\u{203E}');
                }
                0x00..=0x7F if b != 0x0E && b != 0x0F && b != 0x1B && b != 0x5C && b != 0x7E => {
                    state.iso_output_flag = false;
                    out.push(b as char);
                }
                _ => {
                    state.iso_output_flag = false;
                    emit_err(out, fatal)?;
                }
            },
            IsoState::Katakana => match b {
                0x1B => state.iso_state = IsoState::EscapeStart,
                0x21..=0x5F => {
                    state.iso_output_flag = false;
                    out.push(tables::iso2022jp_katakana(usize::from(b - 0x21)).unwrap());
                }
                _ => {
                    state.iso_output_flag = false;
                    emit_err(out, fatal)?;
                }
            },
            IsoState::LeadByte => match b {
                0x1B => state.iso_state = IsoState::EscapeStart,
                0x21..=0x7E => {
                    state.iso_output_flag = false;
                    state.lead = b;
                    state.iso_state = IsoState::TrailByte;
                }
                _ => {
                    state.iso_output_flag = false;
                    emit_err(out, fatal)?;
                }
            },
            IsoState::TrailByte => match b {
                0x1B => {
                    state.iso_state = IsoState::EscapeStart;
                    emit_err(out, fatal)?;
                }
                0x21..=0x7E => {
                    state.iso_state = IsoState::LeadByte;
                    let p = usize::from(state.lead - 0x21) * 94 + usize::from(b - 0x21);
                    if let Some(c) = tables::jis0208(p) {
                        out.push(c);
                    } else {
                        emit_err(out, fatal)?;
                    }
                }
                _ => {
                    state.iso_state = IsoState::LeadByte;
                    emit_err(out, fatal)?;
                }
            },
            IsoState::EscapeStart => {
                if b == 0x24 || b == 0x28 {
                    state.lead = b;
                    state.iso_state = IsoState::Escape;
                } else {
                    push_front(&mut queue, &mut i, &[b]);
                    state.iso_output_flag = false;
                    state.iso_state = state.iso_out;
                    emit_err(out, fatal)?;
                }
            }
            IsoState::Escape => {
                let lead = std::mem::take(&mut state.lead);
                let target = match (lead, b) {
                    (0x28, 0x42) => Some(IsoState::Ascii),
                    (0x28, 0x4A) => Some(IsoState::Roman),
                    (0x28, 0x49) => Some(IsoState::Katakana),
                    (0x24, 0x40) | (0x24, 0x42) => Some(IsoState::LeadByte),
                    _ => None,
                };
                if let Some(s) = target {
                    state.iso_state = s;
                    state.iso_out = s;
                    let flag = state.iso_output_flag;
                    state.iso_output_flag = true;
                    if flag {
                        emit_err(out, fatal)?;
                    }
                } else {
                    push_front(&mut queue, &mut i, &[lead, b]);
                    state.iso_output_flag = false;
                    state.iso_state = state.iso_out;
                    emit_err(out, fatal)?;
                }
            }
        }
    }
    if !stream {
        match state.iso_state {
            IsoState::TrailByte => {
                state.iso_state = IsoState::LeadByte;
                emit_err(out, fatal)?;
            }
            IsoState::EscapeStart => {
                state.iso_output_flag = false;
                state.iso_state = state.iso_out;
                emit_err(out, fatal)?;
            }
            IsoState::Escape => {
                let lead = std::mem::take(&mut state.lead);
                state.iso_output_flag = false;
                state.iso_state = state.iso_out;
                emit_err(out, fatal)?;
                if lead != 0 {
                    // Process the deferred lead byte in the restored output state.
                    decode_iso_2022_jp(state, &[lead], false, fatal, out)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// WHATWG Encoding Standard §10.1.1 & §10.2.1: GBK / gb18030 decoder.
pub(super) fn decode_gb18030(
    state: &mut LegacyState,
    bytes: &[u8],
    stream: bool,
    fatal: bool,
    out: &mut String,
) -> Result<(), InvalidEncoding> {
    let mut queue: Vec<u8> = bytes.to_vec();
    let mut i = 0usize;
    let push_front = |q: &mut Vec<u8>, pos: &mut usize, items: &[u8]| {
        if *pos >= items.len() {
            *pos -= items.len();
            q[*pos..*pos + items.len()].copy_from_slice(items);
        } else {
            let mut next = Vec::with_capacity(items.len() + q.len() - *pos);
            next.extend_from_slice(items);
            next.extend_from_slice(&q[*pos..]);
            *q = next;
            *pos = 0;
        }
    };
    while i < queue.len() {
        let b = queue[i];
        i += 1;
        if state.third != 0 {
            if !(0x30..=0x39).contains(&b) {
                let s = std::mem::take(&mut state.second);
                let t = std::mem::take(&mut state.third);
                state.lead = 0;
                push_front(&mut queue, &mut i, &[s, t, b]);
                emit_err(out, fatal)?;
                continue;
            }
            let f = u32::from(std::mem::take(&mut state.lead));
            let s = u32::from(std::mem::take(&mut state.second));
            let t = u32::from(std::mem::take(&mut state.third));
            let pointer = (((f - 0x81) * 10 + (s - 0x30)) * 126 + (t - 0x81)) * 10 + u32::from(b - 0x30);
            if let Some(c) = tables::gb18030_ranges(pointer) {
                out.push(c);
            } else {
                emit_err(out, fatal)?;
            }
            continue;
        }
        if state.second != 0 {
            if (0x81..=0xFE).contains(&b) {
                state.third = b;
            } else {
                let s = std::mem::take(&mut state.second);
                state.lead = 0;
                push_front(&mut queue, &mut i, &[s, b]);
                emit_err(out, fatal)?;
            }
            continue;
        }
        if state.lead != 0 {
            if (0x30..=0x39).contains(&b) {
                state.second = b;
                continue;
            }
            let lead = std::mem::take(&mut state.lead);
            let offset: u8 = if b < 0x7F { 0x40 } else { 0x41 };
            let mut ch = None;
            if (0x40..=0x7E).contains(&b) || (0x80..=0xFE).contains(&b) {
                let p = usize::from(lead - 0x81) * 190 + usize::from(b - offset);
                ch = tables::gb18030(p);
            }
            if let Some(c) = ch {
                out.push(c);
                continue;
            }
            if b <= 0x7F {
                i -= 1;
            }
            emit_err(out, fatal)?;
            continue;
        }
        if b <= 0x7F {
            out.push(b as char);
        } else if b == 0x80 {
            out.push('\u{20AC}');
        } else if (0x81..=0xFE).contains(&b) {
            state.lead = b;
        } else {
            emit_err(out, fatal)?;
        }
    }
    if !stream && (state.lead != 0 || state.second != 0 || state.third != 0) {
        state.lead = 0;
        state.second = 0;
        state.third = 0;
        emit_err(out, fatal)?;
    }
    Ok(())
}

/// WHATWG Encoding Standard §11.1.1: Big5 decoder.
pub(super) fn decode_big5(
    state: &mut LegacyState,
    bytes: &[u8],
    stream: bool,
    fatal: bool,
    out: &mut String,
) -> Result<(), InvalidEncoding> {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        i += 1;
        if state.lead != 0 {
            let lead = std::mem::take(&mut state.lead);
            let offset: u8 = if b < 0x7F { 0x40 } else { 0x62 };
            let mut pointer = None;
            if (0x40..=0x7E).contains(&b) || (0xA1..=0xFE).contains(&b) {
                pointer = Some(usize::from(lead - 0x81) * 157 + usize::from(b - offset));
            }
            if let Some(p) = pointer {
                match p {
                    1133 => {
                        out.push_str("\u{00CA}\u{0304}");
                        continue;
                    }
                    1135 => {
                        out.push_str("\u{00CA}\u{030C}");
                        continue;
                    }
                    1164 => {
                        out.push_str("\u{00EA}\u{0304}");
                        continue;
                    }
                    1166 => {
                        out.push_str("\u{00EA}\u{030C}");
                        continue;
                    }
                    _ => {
                        if let Some(c) = tables::big5(p) {
                            out.push(c);
                            continue;
                        }
                    }
                }
            }
            if b <= 0x7F {
                i -= 1;
            }
            emit_err(out, fatal)?;
            continue;
        }
        if b <= 0x7F {
            out.push(b as char);
        } else if (0x81..=0xFE).contains(&b) {
            state.lead = b;
        } else {
            emit_err(out, fatal)?;
        }
    }
    if !stream && state.lead != 0 {
        state.lead = 0;
        emit_err(out, fatal)?;
    }
    Ok(())
}

/// WHATWG Encoding Standard §13.1.1: EUC-KR decoder.
pub(super) fn decode_euc_kr(
    state: &mut LegacyState,
    bytes: &[u8],
    stream: bool,
    fatal: bool,
    out: &mut String,
) -> Result<(), InvalidEncoding> {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        i += 1;
        if state.lead != 0 {
            let lead = std::mem::take(&mut state.lead);
            if (0x41..=0xFE).contains(&b) {
                let p = usize::from(lead - 0x81) * 190 + usize::from(b - 0x41);
                if let Some(c) = tables::euc_kr(p) {
                    out.push(c);
                    continue;
                }
            }
            if b <= 0x7F {
                i -= 1;
            }
            emit_err(out, fatal)?;
            continue;
        }
        if b <= 0x7F {
            out.push(b as char);
        } else if (0x81..=0xFE).contains(&b) {
            state.lead = b;
        } else {
            emit_err(out, fatal)?;
        }
    }
    if !stream && state.lead != 0 {
        state.lead = 0;
        emit_err(out, fatal)?;
    }
    Ok(())
}
