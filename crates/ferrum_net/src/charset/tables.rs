//! Embedded WHATWG Encoding Standard lookup tables.
//!
//! Origin: https://encoding.spec.whatwg.org/ (CC0 1.0 Universal, see data/LICENSE.txt).
//! Regenerated via `python -X utf8 tools/encoding_tables.py target/qa-ferrum/whatwg-encoding`.

const SINGLE_BYTE: &[u8] = include_bytes!("data/single_byte.bin");
const ISO2022JP_KATAKANA: &[u8] = include_bytes!("data/iso2022jp_katakana.bin");
const JIS0208: &[u8] = include_bytes!("data/jis0208.bin");
const JIS0212: &[u8] = include_bytes!("data/jis0212.bin");
const EUC_KR: &[u8] = include_bytes!("data/euc_kr.bin");
const GB18030: &[u8] = include_bytes!("data/gb18030.bin");
const BIG5: &[u8] = include_bytes!("data/big5.bin");
const GB18030_RANGES: &[u8] = include_bytes!("data/gb18030_ranges.bin");

#[inline]
fn lookup_u16(table: &[u8], pointer: usize) -> Option<char> {
    let off = pointer.checked_mul(2)?;
    let pair = table.get(off..off + 2)?;
    let cp = u16::from_le_bytes([pair[0], pair[1]]) as u32;
    (cp != 0).then(|| char::from_u32(cp)).flatten()
}

#[inline]
pub(super) fn single_byte(table_idx: usize, byte: u8) -> Option<char> {
    debug_assert!(byte >= 0x80);
    lookup_u16(SINGLE_BYTE, table_idx * 128 + usize::from(byte - 0x80))
}

#[inline]
pub(super) fn iso2022jp_katakana(pointer: usize) -> Option<char> {
    lookup_u16(ISO2022JP_KATAKANA, pointer)
}

#[inline]
pub(super) fn jis0208(pointer: usize) -> Option<char> {
    lookup_u16(JIS0208, pointer)
}

#[inline]
pub(super) fn jis0212(pointer: usize) -> Option<char> {
    lookup_u16(JIS0212, pointer)
}

#[inline]
pub(super) fn euc_kr(pointer: usize) -> Option<char> {
    lookup_u16(EUC_KR, pointer)
}

#[inline]
pub(super) fn gb18030(pointer: usize) -> Option<char> {
    lookup_u16(GB18030, pointer)
}

#[inline]
pub(super) fn big5(pointer: usize) -> Option<char> {
    let off = pointer.checked_mul(4)?;
    let quad = BIG5.get(off..off + 4)?;
    let cp = u32::from_le_bytes([quad[0], quad[1], quad[2], quad[3]]);
    (cp != 0).then(|| char::from_u32(cp)).flatten()
}

/// WHATWG Encoding Standard §10.1.1: index gb18030 ranges code point.
pub(super) fn gb18030_ranges(pointer: u32) -> Option<char> {
    if (pointer > 39_419 && pointer < 189_000) || pointer > 1_237_575 {
        return None;
    }
    if pointer == 7457 {
        return Some('\u{E7C7}');
    }
    let count = GB18030_RANGES.len() / 8;
    let entry = |i: usize| {
        let base = i * 8;
        let p = u32::from_le_bytes(GB18030_RANGES[base..base + 4].try_into().unwrap());
        let c = u32::from_le_bytes(GB18030_RANGES[base + 4..base + 8].try_into().unwrap());
        (p, c)
    };
    // Find the last tuple whose first item (pointer) is <= pointer.
    let mut lo = 0usize;
    let mut hi = count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if entry(mid).0 <= pointer {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo == 0 {
        return None;
    }
    let (offset, cp_offset) = entry(lo - 1);
    char::from_u32(cp_offset + pointer - offset)
}
