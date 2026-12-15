//! URL Standard domain parser ToASCII, UTS #46 nontransitional processing.
use super::{normalize, properties, punycode, range_value, sequence};
use std::borrow::Cow;
const TABLE: &[u8] = include_bytes!("data/mapping.bin");

fn mapping(c: char) -> u32 {
    range_value(TABLE, c)
}

fn joining(c: char) -> u32 {
    properties(c) >> 13
}
fn joiners(label: &str) -> bool {
    // RFC 5892 Appendix A. ZWJ requires a virama. ZWNJ also admits
    // a context with joining letters separated by transparent marks.
    for (i, c) in label
        .char_indices()
        .filter(|&(_, c)| matches!(c, '\u{200c}' | '\u{200d}'))
    {
        let before = &label[..i];
        if before
            .chars()
            .next_back()
            .is_some_and(|prev| properties(prev) as u8 == 9)
        {
            continue;
        }
        if c == '\u{200d}' {
            return false;
        }
        let left = before.chars().rev().map(joining).find(|j| *j != 5);
        let right = label[i + c.len_utf8()..]
            .chars()
            .map(joining)
            .find(|j| *j != 5);
        if !matches!(left, Some(1 | 3)) || !matches!(right, Some(1 | 2)) {
            return false;
        }
    }
    true
}
fn bidi(c: char) -> u32 {
    (properties(c) >> 8) & 15
}
fn valid_direction(label: &str) -> bool {
    // RFC 5893 section 2. Index order is declared in tools/unicode_tables.py.
    const L: u32 = 0;
    const R: u32 = 1;
    const AL: u32 = 2;
    const EN: u32 = 3;
    const AN: u32 = 4;
    const NSM: u32 = 10;
    let rtl = match label.chars().next().map(bidi) {
        None => return true,
        Some(L) => false,
        Some(R | AL) => true,
        _ => return false,
    };
    let mut last = NSM;
    let mut number = None;
    for class in label.chars().map(bidi) {
        if class == NSM {
            continue;
        }
        last = class;
        if class > NSM || rtl && class == L || !rtl && matches!(class, R | AL | AN) {
            return false;
        }
        if matches!(class, EN | AN) && number.replace(class).is_some_and(|prev| prev != class) {
            return false;
        }
    }
    if rtl {
        matches!(last, R | AL | EN | AN)
    } else {
        matches!(last, L | EN)
    }
}

pub(crate) fn to_ascii(domain: &str) -> Option<String> {
    if domain.len() > 65536 {
        return None;
    }
    // The non-strict WHATWG parser lowercases a fully ASCII input even
    // when it has an unrecognized A-label. Never display it as Unicode.
    if domain.is_ascii() {
        return Some(domain.to_ascii_lowercase());
    }
    let mut mapped = String::with_capacity(domain.len());
    for c in domain.chars() {
        match mapping(c) {
            0 => mapped.push(c),
            1 => return None,
            2 => {}
            v => mapped.extend(sequence(v)),
        }
        if mapped.len() > 65536 {
            return None;
        }
    }
    let mapped = normalize(&mapped, "NFC").ok()?;
    let mut labels = Vec::new();
    let mut check_bidi = false;
    for label in mapped.split('.') {
        let decoded = if let Some(payload) = label.strip_prefix("xn--") {
            let decoded = punycode::decode(payload)?;
            if decoded.is_ascii() || normalize(&decoded, "NFC").ok()? != decoded {
                return None;
            }
            Cow::Owned(decoded)
        } else {
            Cow::Borrowed(label)
        };
        if decoded.starts_with("xn--")
            || decoded.contains('.')
            || decoded
                .chars()
                .next()
                .is_some_and(|c| properties(c) & 0x1000 != 0)
            || decoded.chars().any(|c| mapping(c) != 0)
            || !joiners(&decoded)
        {
            return None;
        }
        check_bidi |= decoded.chars().any(|c| matches!(bidi(c), 1 | 2 | 4));
        labels.push(decoded);
    }
    let mut result = String::with_capacity(mapped.len());
    for (i, label) in labels.iter().enumerate() {
        if check_bidi && !valid_direction(label) {
            return None;
        }
        if i > 0 {
            result.push('.');
        }
        if label.is_ascii() {
            result.push_str(label);
        } else {
            result.push_str("xn--");
            result.push_str(&punycode::encode(label)?);
        }
    }
    Some(result)
}

#[test]
fn domain_mapping() {
    assert_eq!(
        to_ascii("Пример。РФ").as_deref(),
        Some("xn--e1afmkfd.xn--p1ai")
    );
    assert_eq!(to_ascii("Faß.de").as_deref(), Some("xn--fa-hia.de"));
    assert_eq!(to_ascii("e\u{301}.example"), to_ascii("é.example"));
    for name in [
        "\u{301}a.org",
        "a\u{200d}b.org",
        "aא.test",
        "a\u{202e}b.org",
        "ab\u{fffd}c.org",
    ] {
        assert!(to_ascii(name).is_none(), "{name:?}");
    }
}
