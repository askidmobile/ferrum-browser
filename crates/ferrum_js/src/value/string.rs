//! JavaScript strings are values. Short UTF-8 payloads fit alongside a number
//! or object reference. Longer strings share a buffer and may reuse its spare
//! capacity only after evaluating the RHS and releasing all other references.
use std::{cmp::Ordering, fmt, ops::Deref, sync::Arc};
const INLINE: usize = 14;
pub(crate) const MAX_CONCAT: usize = 64 * 1024 * 1024;

#[derive(Clone, Eq, PartialEq)]
pub struct JsString(Storage);

#[derive(Clone, Eq, PartialEq)]
enum Storage {
    Short(u8, [u8; INLINE]),
    Long(u32, Arc<String>),
    // Only ill-formed UTF-16 needs a second representation. DOM operations
    // taking USVString and the renderer consume the replacement view.
    Wide(Arc<(String, Vec<u16>)>),
}

#[inline(always)]
fn utf16_len_u8_slice(bytes: &[u8]) -> u8 {
    // Valid UTF-8 maps every non-continuation byte (`b as i8 >= -64`, i.e. not
    // in `0x80..=0xBF`) to 1 UTF-16 unit, plus 1 extra unit for every 4-byte
    // lead byte (`b >= 0xF0`, surrogate pair). For slices of at most 64 bytes
    // the maximum possible sum is 128 <= u8::MAX, keeping the accumulator in
    // 8-bit lanes so LLVM auto-vectorizes on both x86-64 SSE2 and AArch64 NEON.
    let mut sum = 0u8;
    for &b in bytes {
        sum += u8::from((b as i8) >= -64) + u8::from(b >= 0xF0);
    }
    sum
}

#[inline(never)]
fn utf16_len_direct(bytes: &[u8]) -> usize {
    let mut total = 0usize;
    let mut chunks = bytes.chunks_exact(64);
    for chunk in &mut chunks {
        total += utf16_len_u8_slice(chunk) as usize;
    }
    total + utf16_len_u8_slice(chunks.remainder()) as usize
}

#[inline(never)]
fn utf16_len_long(bytes: &[u8]) -> usize {
    // One-way 64-byte ASCII prefix skip: pure ASCII and late-non-ASCII strings
    // run at full SIMD `is_ascii()` bandwidth (zero XMM spills), while dense
    // non-ASCII strings exit on the first non-ASCII block into branchless SIMD
    // counting without re-checking `is_ascii()` on subsequent blocks.
    let mut rest = bytes;
    while let Some((chunk, next)) = rest.split_first_chunk::<64>() {
        if !chunk.is_ascii() {
            return (bytes.len() - rest.len()) + utf16_len_direct(rest);
        }
        rest = next;
    }
    if rest.is_ascii() {
        bytes.len()
    } else {
        (bytes.len() - rest.len()) + utf16_len_direct(rest)
    }
}

/// Count UTF-16 code units in a valid UTF-8 `&str` without decoding scalar
/// values, keeping zero-regression short-ASCII speed and full SIMD throughput
/// on both ASCII and non-ASCII strings.
#[inline]
pub(crate) fn utf16_len_str(s: &str) -> usize {
    let bytes = s.as_bytes();
    if bytes.len() < 64 {
        if bytes.is_ascii() {
            return bytes.len();
        }
        return utf16_len_direct(bytes);
    }
    utf16_len_long(bytes)
}

impl JsString {
    /// Canonical view for the AST wire codec: `Some((lossy_view, raw_units))`
    /// for ill-formed UTF-16 (`Wide`) storage, `None` for valid UTF-8 storage.
    pub(crate) fn wire_wide(&self) -> Option<(&str, &[u16])> {
        match &self.0 {
            Storage::Wide(data) => Some((data.0.as_str(), data.1.as_slice())),
            _ => None,
        }
    }

    /// Rebuilds ill-formed UTF-16 storage from wire data.
    pub(crate) fn from_wire_wide(text: String, units: Vec<u16>) -> Self {
        Self(Storage::Wide(Arc::new((text, units))))
    }

    /// Owned allocation sizes for bounded deferred destruction. Shared
    /// allocations are counted per reference, including the Arc counters.
    #[inline]
    pub(crate) fn buffer_bytes(&self) -> usize {
        let header = 2 * std::mem::size_of::<usize>();
        match &self.0 {
            Storage::Short(..) => 0,
            Storage::Long(_, text) => header + std::mem::size_of::<String>() + text.capacity(),
            Storage::Wide(data) => header + std::mem::size_of::<(String, Vec<u16>)>()
                + data.0.capacity() + data.1.capacity() * 2,
        }
    }

    /// Identity of the out-of-line allocation for deduplicated heap
    /// accounting. Inline short strings own no heap buffer (`None`); long and
    /// wide strings share one `Arc` allocation between clones.
    #[inline]
    pub(crate) fn allocation_ptr(&self) -> Option<usize> {
        match &self.0 {
            Storage::Short(..) => None,
            Storage::Long(_, text) => Some(std::sync::Arc::as_ptr(text) as usize),
            Storage::Wide(data) => Some(std::sync::Arc::as_ptr(data) as usize),
        }
    }

    pub(crate) fn from_units(units: &[u16]) -> Self {
        match String::from_utf16(units) {
            Ok(s) => Self::from(s),
            Err(_) => Self(Storage::Wide(Arc::new((
                String::from_utf16_lossy(units),
                units.into(),
            )))),
        }
    }
    pub(crate) fn unit(unit: u16) -> Self {
        if unit < 128 {
            let mut buf = [0; INLINE];
            buf[0] = unit as u8;
            return Self(Storage::Short(1, buf));
        }
        if let Some(c) = char::from_u32(unit as u32) {
            Self::short(c.encode_utf8(&mut [0; 4]))
        } else {
            Self::from_units(&[unit])
        }
    }
    pub(crate) fn raw_units(&self) -> Option<&[u16]> {
        if let Storage::Wide(s) = &self.0 {
            Some(&s.1)
        } else {
            None
        }
    }
    /// Apply Unicode operations separately to valid spans. A lone UTF-16
    /// surrogate is a boundary for both normalization and contextual casing.
    pub(crate) fn transform(
        &self,
        map: impl Fn(&str) -> Result<String, &'static str>,
    ) -> Result<Self, &'static str> {
        let Some(raw) = self.raw_units() else {
            return map(self).map(Self::from);
        };
        let mut result = Vec::with_capacity(raw.len());
        let mut part = String::new();
        for c in char::decode_utf16(raw.iter().copied()) {
            match c {
                Ok(c) => part.push(c),
                Err(err) => {
                    if !part.is_empty() {
                        result.extend(map(&part)?.encode_utf16());
                        part.clear();
                    }
                    result.push(err.unpaired_surrogate());
                }
            }
        }
        result.extend(map(&part)?.encode_utf16());
        Ok(Self::from_units(&result))
    }
    pub(crate) fn units(&self) -> impl Iterator<Item = u16> + '_ {
        let units = self.raw_units();
        units
            .unwrap_or(&[])
            .iter()
            .copied()
            .chain(if units.is_some() { "" } else { &**self }.encode_utf16())
    }
    pub(crate) fn append_js(&mut self, right: &Self) {
        if right.is_empty() {
            return;
        }
        if self.is_empty() {
            *self = right.clone();
            return;
        }
        if self.raw_units().is_none() && right.raw_units().is_none() {
            if let Storage::Short(len, buf) = &mut self.0 {
                let n = *len as usize + right.len();
                if n <= INLINE {
                    buf[*len as usize..n].copy_from_slice(right.as_bytes());
                    *len = n as u8;
                    return;
                }
            }
            self.append_valid(right, right.utf16_len());
            return;
        }
        if let Storage::Wide(data) = &mut self.0
            && let Some((text, units)) = Arc::get_mut(data)
        {
            // The lossy DOM view is also appendable unless the two pieces
            // form a new surrogate pair across their shared boundary.
            let joins_pair = matches!(units.last(), Some(0xd800..=0xdbff))
                && matches!(right.raw_units().and_then(|u| u.first()), Some(0xdc00..=0xdfff));
            if !joins_pair {
                text.push_str(right);
                units.extend(right.units());
                return;
            }
        }
        let units = self.units().chain(right.units()).collect::<Vec<_>>();
        *self = Self::from_units(&units);
    }
    pub(crate) fn finish_literal(mut units: Vec<u16>, tail: String) -> Self {
        if units.is_empty() {
            Self::from(tail)
        } else {
            units.extend(tail.encode_utf16());
            Self::from_units(&units)
        }
    }
    pub(crate) fn push_unit(units: &mut Vec<u16>, tail: &mut String, u: u16) {
        units.extend(tail.encode_utf16());
        tail.clear();
        units.push(u);
    }
    /// Decimal property keys for array indices always fit inline.
    pub(crate) fn index(mut n: u32) -> Self {
        let mut bytes = [0; INLINE];
        if n < 10 {
            bytes[0] = b'0' + n as u8;
            return Self(Storage::Short(1, bytes));
        }
        let len = n.ilog10() as usize + 1;
        for digit in bytes[..len].iter_mut().rev() {
            *digit = b'0' + (n % 10) as u8;
            n /= 10;
        }
        Self(Storage::Short(len as u8, bytes))
    }
    fn short(s: &str) -> Self {
        let mut buf = [0; INLINE];
        buf[..s.len()].copy_from_slice(s.as_bytes());
        Self(Storage::Short(s.len() as u8, buf))
    }

    pub(crate) fn same_buffer(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Storage::Long(_, a), Storage::Long(_, b)) => Arc::ptr_eq(a, b),
            (Storage::Wide(a), Storage::Wide(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    #[inline]
    pub(crate) fn utf16_len_str(s: &str) -> usize {
        utf16_len_str(s)
    }

    pub(crate) fn utf16_len(&self) -> usize {
        match self.0 {
            Storage::Short(len, ref buf) => {
                let bytes = &buf[..usize::from(len).min(INLINE)];
                if bytes.is_ascii() {
                    bytes.len()
                } else {
                    utf16_len_direct(bytes)
                }
            }
            Storage::Long(n, _) => n as usize,
            Storage::Wide(ref s) => s.1.len(),
        }
    }

    pub(crate) fn append(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        if self.raw_units().is_some() {
            self.append_js(&Self::from(s));
            return;
        }
        if let Storage::Short(len, buf) = &mut self.0 {
            let n = *len as usize + s.len();
            if n <= INLINE {
                buf[*len as usize..n].copy_from_slice(s.as_bytes());
                *len = n as u8;
                return;
            }
        }
        self.append_valid(s, utf16_len_str(s));
    }

    fn append_valid(&mut self, s: &str, extra_units: usize) {
        let n = self.len() + s.len();
        if n <= INLINE
            && let Storage::Short(len, buf) = &mut self.0
        {
            buf[*len as usize..n].copy_from_slice(s.as_bytes());
            *len = n as u8;
            return;
        }
        if let Storage::Long(units, v) = &mut self.0
            && let Some(v) = Arc::get_mut(v)
        {
            v.push_str(s);
            *units += extra_units as u32;
        } else {
            // A shared prefix already knows its UTF-16 length. Scanning
            // the whole prefix again is especially costly on non-ASCII text.
            let units = self.utf16_len() + extra_units;
            let mut buf = String::with_capacity(n);
            buf.push_str(self);
            buf.push_str(s);
            *self = Self(Storage::Long(units as u32, Arc::new(buf)));
        }
    }
}
impl JsString {
    /// If this string is valid ASCII (UTF-16 length equals byte length),
    /// return its length without rescanning long shared buffers.
    #[inline]
    pub(crate) fn ascii_len(&self) -> Option<usize> {
        match &self.0 {
            Storage::Short(..) => self.is_ascii().then(|| self.len()),
            Storage::Long(n, _) => (*n as usize == self.len()).then(|| self.len()),
            Storage::Wide(_) => None,
        }
    }
    /// Build from a String already known to contain only ASCII bytes.
    pub(crate) fn from_ascii_owned(s: String) -> Self {
        if s.len() <= INLINE {
            Self::short(&s)
        } else {
            Self(Storage::Long(s.len() as u32, Arc::new(s)))
        }
    }
}

impl From<String> for JsString {
    fn from(s: String) -> Self {
        if s.len() <= INLINE {
            Self::short(&s)
        } else {
            Self(Storage::Long(utf16_len_str(&s) as u32, Arc::new(s)))
        }
    }
}
impl From<&str> for JsString {
    fn from(s: &str) -> Self {
        if s.len() <= INLINE {
            Self::short(s)
        } else {
            Self::from(s.to_owned())
        }
    }
}
impl Deref for JsString {
    type Target = str;
    fn deref(&self) -> &str {
        match &self.0 {
            // `short` and every mutating path only write bytes sourced from
            // valid `&str`/`String` values, so the inline slice is always
            // valid UTF-8. Skipping re-validation matters because every
            // short string deref otherwise scans its bytes.
            Storage::Short(n, b) => unsafe {
                std::str::from_utf8_unchecked(&b[..*n as usize])
            },
            Storage::Long(_, s) => s,
            Storage::Wide(s) => &s.0,
        }
    }
}
// Lexical bindings can be looked up by borrowed source text. Hash
// exactly the same bytes as str, independent of the storage variant.
impl std::borrow::Borrow<str> for JsString {
    fn borrow(&self) -> &str {
        self
    }
}
impl std::hash::Hash for JsString {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        (**self).hash(h)
    }
}
impl AsRef<str> for JsString {
    fn as_ref(&self) -> &str {
        self
    }
}
impl fmt::Debug for JsString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}
impl fmt::Display for JsString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self)
    }
}
impl PartialOrd for JsString {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for JsString {
    fn cmp(&self, other: &Self) -> Ordering {
        // UTF-16 code unit order differs from scalar order for astral text.
        if self.utf16_len() == self.len() && other.utf16_len() == other.len() {
            (**self).cmp(other)
        } else {
            self.units().cmp(other.units())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inline_indices_are_canonical() {
        for n in [
            0,
            1,
            9,
            10,
            99,
            100,
            255,
            1024,
            99999,
            1_000_000,
            1_000_000_000,
            u32::MAX,
        ] {
            let s = JsString::index(n);
            assert_eq!(s, JsString::from(n.to_string()));
        }
    }
    #[test]
    fn appending_code_units_preserves_unpaired_surrogates_and_the_dom_view() {
        for prefix in [
            vec![],
            vec![0xd800],
            vec![0xdc00, 0x0041, 0xdbff],
            vec![0x00ff; 48],
            vec![0xd83d, 0xde80, 0x00e9],
        ] {
            for tail in [
                vec![0xdc01, 0x0061, 0xd800],
                vec![0x0000, 0x00e9],
                vec![0x20; 36],
                vec![0xdbff, 0xdfff],
                vec![],
            ] {
                let mut s = JsString::from_units(&prefix);
                let expected = [prefix.as_slice(), tail.as_slice()].concat();
                s.append_js(&JsString::from_units(&tail));
                assert_eq!(s, JsString::from_units(&expected));
                assert_eq!(s.utf16_len(), expected.len());
                assert_eq!(s.as_ref(), String::from_utf16_lossy(&expected));
                assert_eq!(s.units().collect::<Vec<_>>(), expected);
            }
        }
    }
    #[test]
    fn short_transition_and_aliases_are_immutable() {
        for n in 0..32 {
            let prefix = "x".repeat(n);
            let mut v = JsString::from(prefix.as_str());
            for suffix in ["", "abc", "я", "✨", "🪐", "xyz"] {
                let prior = v.clone();
                let expected = format!("{prior}{suffix}");
                v.append(suffix);
                assert_eq!(v, JsString::from(expected.clone()));
                assert_eq!(v.as_ref(), expected);
                assert_eq!(prior.len() + suffix.len(), v.len());
            }
        }
        assert!(JsString::from("🌝") < JsString::from("\u{e001}"));
    }

    #[inline(never)]
    fn ref_encode_utf16(s: &str) -> usize {
        s.encode_utf16().count()
    }

    #[inline(never)]
    fn ref_old_unit_count(s: &str) -> usize {
        if s.is_ascii() {
            s.len()
        } else {
            s.encode_utf16().count()
        }
    }

    #[inline(never)]
    fn utf16_len_direct_no_ascii(s: &str) -> usize {
        utf16_len_direct(s.as_bytes())
    }

    #[inline(never)]
    fn utf16_len_upfront_is_ascii(s: &str) -> usize {
        if s.is_ascii() {
            return s.len();
        }
        utf16_len_direct_no_ascii(s)
    }

    fn next_u64(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        x
    }

    fn assert_utf16_len_matches(label: &str, s: &str) {
        let expected = ref_encode_utf16(s);
        let actual = utf16_len_str(s);
        assert_eq!(
            actual, expected,
            "utf16_len_str mismatch ({label}, byte_len={})",
            s.len()
        );
        assert_eq!(
            utf16_len_direct_no_ascii(s),
            expected,
            "utf16_len_direct_no_ascii mismatch ({label}, byte_len={})",
            s.len()
        );
        assert_eq!(
            utf16_len_upfront_is_ascii(s),
            expected,
            "utf16_len_upfront_is_ascii mismatch ({label}, byte_len={})",
            s.len()
        );
        let js = JsString::from(s);
        assert_eq!(
            js.utf16_len(),
            expected,
            "JsString::utf16_len mismatch ({label}, byte_len={})",
            s.len()
        );
        assert_eq!(
            js.ascii_len(),
            s.is_ascii().then_some(s.len()),
            "JsString::ascii_len mismatch ({label}, byte_len={})",
            s.len()
        );
    }

    #[test]
    fn utf16_len_str_matches_reference_across_classes_offsets_and_boundaries() {
        // Empty and pure ASCII lengths 0..=128
        for len in 0..=128 {
            let s = "a".repeat(len);
            assert_utf16_len_matches("ascii", &s);
        }

        // Single-class UTF-8 lengths: 2-byte BMP, 3-byte BMP, U+FFFD, 4-byte astral
        for (name, ch) in [
            ("bmp2_low", '\u{0080}'),
            ("bmp2_e_acute", 'é'),
            ("bmp2_cyrillic", 'Я'),
            ("bmp2_high", '\u{07FF}'),
            ("bmp3_low", '\u{0800}'),
            ("bmp3_line_sep", '\u{2028}'),
            ("bmp3_euro", '€'),
            ("bmp3_cjk", '中'),
            ("bmp3_fffd", '\u{FFFD}'),
            ("bmp3_high", '\u{FFFF}'),
            ("astral_low", '\u{10000}'),
            ("astral_emoji", '😀'),
            ("astral_planet", '🪐'),
            ("astral_max", '\u{10FFFF}'),
        ] {
            for count in 0..=96 {
                let s: String = std::iter::repeat_n(ch, count).collect();
                assert_utf16_len_matches(name, &s);
            }
        }

        // Mixed strings with non-ASCII placed at every offset 0..=64 inside a 96-byte buffer
        for (name, ch) in [
            ("offset_bmp2", 'é'),
            ("offset_bmp3", '€'),
            ("offset_fffd", '\u{FFFD}'),
            ("offset_astral", '😀'),
        ] {
            for offset in 0..=64 {
                let mut s = "x".repeat(offset);
                s.push(ch);
                let tail = 96usize.saturating_sub(s.len());
                s.push_str(&"y".repeat(tail));
                assert_utf16_len_matches(name, &s);
            }
        }

        // Boundary byte lengths around 16/32/64/128/4096
        for target_bytes in [15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129, 4095, 4096, 4097] {
            let ascii = "A".repeat(target_bytes);
            assert_utf16_len_matches("boundary_ascii", &ascii);

            let mut late = "A".repeat(target_bytes.saturating_sub(4));
            late.push('😀');
            assert_utf16_len_matches("boundary_late_astral", &late);

            let mut late_fffd = "A".repeat(target_bytes.saturating_sub(3));
            late_fffd.push('\u{FFFD}');
            assert_utf16_len_matches("boundary_late_fffd", &late_fffd);

            let mut mixed = String::with_capacity(target_bytes + 4);
            let palette = ['a', 'é', '€', '\u{FFFD}', '😀', 'z'];
            let mut idx = 0usize;
            while mixed.len() < target_bytes {
                mixed.push(palette[idx % palette.len()]);
                idx += 1;
            }
            assert_utf16_len_matches("boundary_mixed", &mixed);
        }
    }

    #[test]
    fn utf16_len_str_matches_reference_on_seeded_random_utf8() {
        let seed = 0xA11_CAFE_BEEF_1234u64;
        let mut rng = seed;
        let samples = [
            '\0', 'a', 'Z', '\x7f', '\u{0080}', 'é', 'Я', '\u{07FF}', '\u{0800}', '€', '中',
            '\u{D7FF}', '\u{E000}', '\u{FFFD}', '\u{FFFF}', '\u{10000}', '😀', '🪐', '\u{10FFFF}',
        ];
        for case in 0..300 {
            let max_chars = match case % 5 {
                0 => (next_u64(&mut rng) % 24) as usize,
                1 => (next_u64(&mut rng) % 140) as usize,
                2 => 64 + (next_u64(&mut rng) % 256) as usize,
                3 => 512 + (next_u64(&mut rng) % 1024) as usize,
                _ => (next_u64(&mut rng) % 4096) as usize,
            };
            let ascii_bias = case % 4;
            let mut s = String::with_capacity(max_chars * 2);
            for _ in 0..max_chars {
                let r = next_u64(&mut rng);
                let ch = if ascii_bias == 0 && (r & 7) != 0 {
                    (b' ' + ((r >> 3) % 95) as u8) as char
                } else {
                    samples[(r as usize) % samples.len()]
                };
                s.push(ch);
            }
            let expected = ref_encode_utf16(&s);
            let actual = utf16_len_str(&s);
            assert_eq!(
                actual, expected,
                "seeded mismatch seed={seed:#x} case={case} byte_len={}",
                s.len()
            );
            assert_eq!(
                utf16_len_direct_no_ascii(&s),
                expected,
                "seeded direct mismatch seed={seed:#x} case={case} byte_len={}",
                s.len()
            );
            assert_eq!(
                JsString::from(s.as_str()).utf16_len(),
                expected,
                "seeded JsString mismatch seed={seed:#x} case={case} byte_len={}",
                s.len()
            );
        }
    }

    #[test]
    fn js_string_utf16_len_handles_wide_lone_surrogates_and_cached_long() {
        let wide_cases: &[&[u16]] = &[
            &[0xD800],
            &[0xDC00],
            &[0xDC00, 0xD800],
            &[0x0041, 0xD800, 0x0042, 0xDFFF, 0xD83D, 0xDE00],
            &[0xD800, 0xD800, 0xDC00, 0xDC00],
        ];
        for units in wide_cases {
            let s = JsString::from_units(units);
            let raw = s.raw_units().expect("expected Wide storage for lone surrogate");
            assert_eq!(raw, *units);
            assert_eq!(s.utf16_len(), raw.len());
            assert_eq!(s.units().count(), raw.len());
            assert_eq!(s.ascii_len(), None);
        }
        // Long Wide string (> 64 units)
        let mut long_wide: Vec<u16> = "prefix_ascii_segment_".encode_utf16().collect();
        long_wide.extend([0xD800, 0x00E9, 0x20AC, 0xD83D, 0xDE80, 0xDC01]);
        long_wide.extend(std::iter::repeat_n(0x0061u16, 128));
        let lw = JsString::from_units(&long_wide);
        assert_eq!(lw.utf16_len(), lw.raw_units().unwrap().len());
        assert_eq!(lw.utf16_len(), long_wide.len());

        // Cached Long string built via From<String> and incremental append
        let long_text = format!("{}é€😀{}", "a".repeat(80), "b".repeat(80));
        let expected = ref_encode_utf16(&long_text);
        let from_owned = JsString::from(long_text.clone());
        assert_eq!(from_owned.utf16_len(), expected);
        assert_eq!(from_owned.ascii_len(), None);

        let mut built = JsString::from("");
        for chunk in ["a", "bc", "é", "€", "😀", &"x".repeat(70), "🪐", &"y".repeat(70)] {
            built.append(chunk);
        }
        assert_eq!(built.utf16_len(), ref_encode_utf16(&built));
    }

    #[test]
    fn boxed_string_object_keys_use_utf16_len_for_short_long_and_wide() {
        let doc = ferrum_html::parse_html("<!DOCTYPE html><html><body></body></html>");
        let url = ferrum_net::Url::parse("https://ferrum.local/").unwrap();
        let mut rt = crate::JsRuntime::new(doc, url, ferrum_net::HttpClient::new());
        let out = rt
            .eval_script(
                r#"
                const s1 = new String("a😀b");
                const s2 = new String("x".repeat(80) + "€😀");
                const s3 = new String("a\uD800b\uDC00");
                [
                    Object.keys(s1).length, s1.length,
                    Object.keys(s2).length, s2.length,
                    Object.keys(s3).length, s3.length,
                    Object.getOwnPropertyNames(s1).includes("length"),
                    Object.getOwnPropertyNames(s3).length
                ].join(",");
                "#,
            )
            .expect("script should succeed");
        assert_eq!(rt.val_to_string(&out), "4,4,83,83,4,4,true,5");
    }

    fn make_bench_string(dist: &str, target_bytes: usize) -> String {
        if target_bytes == 0 {
            return String::new();
        }
        match dist {
            "pure_ascii" => "a".repeat(target_bytes),
            "late_non_ascii" => {
                if target_bytes < 2 {
                    return "a".to_owned();
                }
                let mut s = "a".repeat(target_bytes - 2);
                s.push('é');
                s
            }
            "utf8_2byte" => "é".repeat((target_bytes / 2).max(1)),
            "utf8_3byte" => "€".repeat((target_bytes / 3).max(1)),
            "utf8_4byte" => "😀".repeat((target_bytes / 4).max(1)),
            "mixed" => {
                let pattern = "hello world! café €100 😀 ";
                let mut s = String::with_capacity(target_bytes + pattern.len());
                while s.len() < target_bytes {
                    s.push_str(pattern);
                }
                let mut cut = target_bytes.min(s.len());
                while !s.is_char_boundary(cut) {
                    cut -= 1;
                }
                s.truncate(cut);
                s
            }
            _ => unreachable!(),
        }
    }

    fn median_and_iqr(samples: &mut [f64]) -> (f64, f64) {
        samples.sort_by(|a, b| a.total_cmp(b));
        let n = samples.len();
        let med = samples[n / 2];
        let q1 = samples[n / 4];
        let q3 = samples[(3 * n) / 4];
        (med, q3 - q1)
    }

    #[test]
    #[ignore = "CPU timing for release builds"]
    fn utf16_len_microbenchmark() {
        use std::hint::black_box;
        use std::time::Instant;

        const PAIRS: usize = 11;
        let sizes = [0usize, 8, 16, 32, 64, 256, 4096, 1_048_576];
        let dists = [
            "pure_ascii",
            "late_non_ascii",
            "utf8_2byte",
            "utf8_3byte",
            "utf8_4byte",
            "mixed",
        ];

        println!(
            "{:<15} {:>9} {:>10} {:>10} {:>10} {:>10} {:>10} {:>8} {:>8} {:>9}",
            "dist",
            "bytes",
            "enc_u16",
            "old_unit",
            "direct",
            "upfront",
            "new_str",
            "vs_enc",
            "vs_old",
            "new_MB/s"
        );

        for dist in dists {
            for size in sizes {
                if size == 0 && dist != "pure_ascii" {
                    continue;
                }
                let input = make_bench_string(dist, size);
                let expected = ref_encode_utf16(&input);
                assert_eq!(ref_old_unit_count(&input), expected);
                assert_eq!(utf16_len_direct_no_ascii(&input), expected);
                assert_eq!(utf16_len_upfront_is_ascii(&input), expected);
                assert_eq!(utf16_len_str(&input), expected);

                let iters: usize = match input.len() {
                    0..=64 => 200_000,
                    65..=512 => 50_000,
                    513..=8192 => 5_000,
                    _ => 40,
                };

                let measure = |f: fn(&str) -> usize| -> f64 {
                    let t0 = Instant::now();
                    let mut acc = 0usize;
                    for _ in 0..iters {
                        acc = acc.wrapping_add(f(black_box(input.as_str())));
                    }
                    let ns = t0.elapsed().as_nanos() as f64 / iters as f64;
                    assert_eq!(black_box(acc), expected.wrapping_mul(iters));
                    ns
                };

                // Warmup all variants
                for f in [
                    ref_encode_utf16 as fn(&str) -> usize,
                    ref_old_unit_count,
                    utf16_len_direct_no_ascii,
                    utf16_len_upfront_is_ascii,
                    utf16_len_str,
                ] {
                    black_box(measure(f));
                }

                // Interleaved AB/BA pairs for each candidate against ref_encode_utf16 / ref_old_unit_count
                let mut t_enc = Vec::with_capacity(PAIRS);
                let mut t_old = Vec::with_capacity(PAIRS);
                let mut t_dir = Vec::with_capacity(PAIRS);
                let mut t_upf = Vec::with_capacity(PAIRS);
                let mut t_new = Vec::with_capacity(PAIRS);
                for p in 0..PAIRS {
                    if p % 2 == 0 {
                        t_enc.push(measure(ref_encode_utf16));
                        t_old.push(measure(ref_old_unit_count));
                        t_dir.push(measure(utf16_len_direct_no_ascii));
                        t_upf.push(measure(utf16_len_upfront_is_ascii));
                        t_new.push(measure(utf16_len_str));
                    } else {
                        t_new.push(measure(utf16_len_str));
                        t_upf.push(measure(utf16_len_upfront_is_ascii));
                        t_dir.push(measure(utf16_len_direct_no_ascii));
                        t_old.push(measure(ref_old_unit_count));
                        t_enc.push(measure(ref_encode_utf16));
                    }
                }

                let (m_enc, _) = median_and_iqr(&mut t_enc);
                let (m_old, _) = median_and_iqr(&mut t_old);
                let (m_dir, _) = median_and_iqr(&mut t_dir);
                let (m_upf, _) = median_and_iqr(&mut t_upf);
                let (m_new, iqr_new) = median_and_iqr(&mut t_new);
                let mb_s = if m_new > 0.0 && !input.is_empty() {
                    (input.len() as f64 / 1_048_576.0) / (m_new * 1e-9)
                } else {
                    0.0
                };
                println!(
                    "{:<15} {:>9} {:>8.1}ns {:>8.1}ns {:>8.1}ns {:>8.1}ns {:>8.1}ns {:>7.2}x {:>7.2}x {:>8.1} (iqr={:.1}ns)",
                    dist,
                    input.len(),
                    m_enc,
                    m_old,
                    m_dir,
                    m_upf,
                    m_new,
                    if m_new > 0.0 { m_enc / m_new } else { 1.0 },
                    if m_new > 0.0 { m_old / m_new } else { 1.0 },
                    mb_s,
                    iqr_new
                );
            }
        }
    }

    #[test]
    #[ignore = "CPU timing for release builds"]
    fn utf16_len_js_visible_benchmark() {
        use std::hint::black_box;
        use std::time::Instant;

        const ROUNDS: usize = 11;
        let doc = ferrum_html::parse_html("<!DOCTYPE html><html><body><p id='t'></p></body></html>");
        let url = ferrum_net::Url::parse("https://ferrum.local/").unwrap();
        let mut rt = crate::JsRuntime::new(doc, url, ferrum_net::HttpClient::new());
        rt.eval_script(
            r#"
            globalThis.__enc = new TextEncoder();
            globalThis.__bufFull = new Uint8Array(65536);
            globalThis.__bufPart = new Uint8Array(4096);
            globalThis.__mixed = ("hello world café €100 😀 ").repeat(1200);
            globalThis.__ascii = ("abcdefgh01234567").repeat(2048);
            const t = document.createTextNode(globalThis.__mixed);
            document.getElementById("t").appendChild(t);
            globalThis.__textNode = t;
            "#,
        )
        .expect("setup failed");

        let cases: &[(&str, &str, f64)] = &[
            (
                "encodeInto_full_mixed",
                "(() => { let s = 0; for (let i = 0; i < 200; i++) s += __enc.encodeInto(__mixed, __bufFull).read; return s; })()",
                200.0 * (25.0 * 1200.0),
            ),
            (
                "encodeInto_trunc_mixed",
                "(() => { let s = 0; for (let i = 0; i < 400; i++) s += __enc.encodeInto(__mixed, __bufPart).read; return s; })()",
                0.0, // verified dynamically below
            ),
            (
                "dom_text_length_mixed",
                "(() => { let s = 0; for (let i = 0; i < 2000; i++) s += __textNode.length; return s; })()",
                2000.0 * (25.0 * 1200.0),
            ),
            (
                "string_replace_mixed",
                "(() => { let s = 0; for (let i = 0; i < 20; i++) s += __mixed.replaceAll('€', '$').length; return s; })()",
                20.0 * (25.0 * 1200.0),
            ),
        ];

        for &(name, script, expected_hint) in cases {
            let parsed = crate::parser::parse_script(script).expect("parse failed");
            let first = rt
                .eval_parsed(&parsed, crate::vm::TASK_STEP_BUDGET)
                .expect("eval failed");
            let expected = match first {
                crate::value::JsVal::Number(n) => n,
                other => panic!("expected number for {name}, got {other:?}"),
            };
            if expected_hint != 0.0 {
                assert_eq!(expected, expected_hint, "unexpected result for {name}");
            }
            // Warmup
            for _ in 0..3 {
                let _ = black_box(rt.eval_parsed(&parsed, crate::vm::TASK_STEP_BUDGET).unwrap());
            }
            let mut times_us = Vec::with_capacity(ROUNDS);
            for _ in 0..ROUNDS {
                let t0 = Instant::now();
                let val = rt.eval_parsed(&parsed, crate::vm::TASK_STEP_BUDGET).unwrap();
                let us = t0.elapsed().as_secs_f64() * 1e6;
                if let crate::value::JsVal::Number(n) = black_box(val) {
                    assert_eq!(n, expected);
                }
                times_us.push(us);
            }
            let (med, iqr) = median_and_iqr(&mut times_us);
            println!(
                "JS {:<24} median={:>8.1}us  iqr={:>6.1}us  result={}",
                name, med, iqr, expected
            );
        }
    }

    #[test]
    fn js_visible_utf16_bench_scripts_execute_repeatedly_with_exact_counts() {
        let doc = ferrum_html::parse_html("<!DOCTYPE html><html><body><p id='t'></p></body></html>");
        let url = ferrum_net::Url::parse("https://ferrum.local/").unwrap();
        let mut rt = crate::JsRuntime::new(doc, url, ferrum_net::HttpClient::new());
        rt.eval_script(
            r#"
            globalThis.__enc = new TextEncoder();
            globalThis.__bufFull = new Uint8Array(512);
            globalThis.__bufPart = new Uint8Array(64);
            globalThis.__mixed = ("hello world café €100 😀 ").repeat(10);
            const t = document.createTextNode(globalThis.__mixed);
            document.getElementById("t").appendChild(t);
            globalThis.__textNode = t;
            "#,
        )
        .expect("setup failed");
        for (script, expected) in [
            (
                "(() => { let s = 0; for (let i = 0; i < 2; i++) s += __enc.encodeInto(__mixed, __bufFull).read; return s; })()",
                500.0,
            ),
            (
                "(() => { let s = 0; for (let i = 0; i < 2; i++) s += __enc.encodeInto(__mixed, __bufPart).read; return s; })()",
                108.0,
            ),
            (
                "(() => { let s = 0; for (let i = 0; i < 2; i++) s += __textNode.length; return s; })()",
                500.0,
            ),
            (
                "(() => { let s = 0; for (let i = 0; i < 2; i++) s += __mixed.replaceAll('€', '$').length; return s; })()",
                500.0,
            ),
        ] {
            let parsed = crate::parser::parse_script(script).expect("parse failed");
            for _ in 0..3 {
                let v = rt
                    .eval_parsed(&parsed, crate::vm::TASK_STEP_BUDGET)
                    .expect("repeated eval failed");
                match v {
                    crate::value::JsVal::Number(n) => assert_eq!(n, expected),
                    other => panic!("expected {expected}, got {other:?}"),
                }
            }
        }
    }
}
