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

fn unit_count(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.encode_utf16().count()
    }
}

impl JsString {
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

    pub(crate) fn utf16_len(&self) -> usize {
        match self.0 {
            Storage::Short(..) => unit_count(self),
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
        self.append_valid(s, unit_count(s));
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
            Self(Storage::Long(unit_count(&s) as u32, Arc::new(s)))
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
}
