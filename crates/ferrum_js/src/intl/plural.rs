//! CLDR plural expressions. Retain the visible fraction, including trailing
//! zeros. The category for a formatted 1.0 can differ from the one for 1.
use super::data::Locale;

struct Operands<'a> {
    integer: &'a str,
    fraction: &'a str,
    trimmed: &'a str,
    exponent: i32,
}
fn numeric(text: &str, modulus: Option<u64>) -> u64 {
    let mut n = 0u64;
    for b in text.bytes() {
        let digit = u64::from(b - b'0');
        n = if let Some(divisor) = modulus {
            (n * 10 + digit) % divisor
        } else {
            n.saturating_mul(10).saturating_add(digit)
        };
    }
    n
}
impl Operands<'_> {
    fn test(&self, expr: &str) -> bool {
        let (left, right, not) = if let Some((l, r)) = expr.split_once(" != ") {
            (l, r, true)
        } else if let Some((l, r)) = expr.split_once(" = ") {
            (l, r, false)
        } else {
            return false;
        };
        let (name, modulus) = if let Some((l, r)) = left.split_once(" % ") {
            (l, r.parse::<u64>().ok().filter(|v| *v > 0))
        } else {
            (left, None)
        };
        let value = match name {
            "n" if !self.trimmed.is_empty() => return not,
            "n" | "i" => numeric(self.integer, modulus),
            "f" => numeric(self.fraction, modulus),
            "t" => numeric(self.trimmed, modulus),
            "v" => self.fraction.len() as u64,
            "w" => self.trimmed.len() as u64,
            "e" | "c" => self.exponent as u64,
            _ => return false,
        };
        let n = modulus.map_or(value, |m| value % m);
        let matched = right.split(',').any(|part| {
            let (lo, hi) = part.split_once("..").unwrap_or((part, part));
            (lo.parse::<u64>().unwrap()..=hi.parse::<u64>().unwrap()).contains(&n)
        });
        matched != not
    }
}
pub(super) fn select(locale: Locale, kind: &str, text: &str, exponent: i32) -> &'static str {
    let Some(rules) = locale.rule(kind) else {
        return "other";
    };
    let (integer, fraction) = text.split_once('.').unwrap_or((text, ""));
    // UTS 35: in 1.2c6 the plural operands describe 1200000. Retain
    // the exponent separately for rules that explicitly test e or c.
    let mut shifted = String::new();
    let (integer, fraction) = if exponent > 0 {
        let n = exponent as usize;
        shifted.push_str(integer);
        shifted.push_str(&fraction[..n.min(fraction.len())]);
        shifted.extend(std::iter::repeat_n('0', n.saturating_sub(fraction.len())));
        (shifted.as_str(), fraction.get(n..).unwrap_or(""))
    } else {
        (integer, fraction)
    };
    let operands = Operands {
        integer,
        fraction,
        trimmed: fraction.trim_end_matches('0'),
        exponent,
    };
    for rule in rules.split('|') {
        if let Some((category, condition)) = rule.split_once(':')
            && condition
                .split(" or ")
                .any(|a| a.split(" and ").all(|b| operands.test(b)))
        {
            return category;
        }
    }
    "other"
}
pub(super) fn categories(locale: Locale, kind: &str) -> Vec<&'static str> {
    let mut result: Vec<_> = locale
        .rule(kind)
        .unwrap_or("")
        .split('|')
        .filter_map(|r| r.split_once(':').map(|x| x.0))
        .collect();
    result.push("other");
    result
}
pub(super) fn range(locale: Locale, start: &str, end: &str) -> &'static str {
    for rule in locale.rule("ranges").unwrap_or("").split('|') {
        if let Some((pair, cat)) = rule.split_once('=')
            && pair.split_once('/') == Some((start, end))
        {
            return cat;
        }
    }
    "other"
}
