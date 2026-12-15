use super::table::{self, Layer, P, T, Weight};
use crate::value::JsString;
use ferrum_net::unicode::normalize;
use std::cmp::Ordering;

#[derive(Default, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    primary: Vec<u32>,
    secondary: Vec<u16>,
    tertiary: Vec<u16>,
    #[cfg(test)]
    quaternary: Vec<u32>,
}

pub(super) struct Order {
    pub sensitivity: &'static str,
    pub ignore: bool,
    pub numeric: bool,
    pub case_first: &'static str,
    pub layers: Vec<Layer>,
    pub flags: u32,
    #[cfg(test)]
    pub shifted_test: bool,
}

/// UTS #10 table 16. The second half of each implicit weight is always
/// a trailing collation element, never a second base letter.
fn implicit(cp: u32) -> [Weight; 2] {
    let (first, rest) = match cp {
        0x17000..=0x187ff | 0x18d00..=0x18d20 => (0xfb00, cp - 0x17000),
        0x18800..=0x18aff | 0x18d80..=0x18df2 => (0xfb01, cp - 0x18800),
        0x1b170..=0x1b2fb => (0xfb02, cp - 0x1b170),
        0x18b00..=0x18cda | 0x18cff => (0xfb03, cp - 0x18b00),
        0x18e00..=0x19191 | 0x191a0..=0x191d2 => (0xfb04, cp - 0x18e00),
        0x3d000..=0x3fc3f => (0xfb05, cp - 0x3d000),
        0x4e00..=0x9fff
        | 0xfa0e
        | 0xfa0f
        | 0xfa11
        | 0xfa13
        | 0xfa14
        | 0xfa1f
        | 0xfa21
        | 0xfa23
        | 0xfa24
        | 0xfa27..=0xfa29 => (0xfb40 + (cp >> 15), cp & 0x7fff),
        0x3400..=0x4dbf
        | 0x20000..=0x2a6df
        | 0x2a700..=0x2b81e
        | 0x2b820..=0x2cead
        | 0x2ceb0..=0x2ebe0
        | 0x2ebf0..=0x2ee5d
        | 0x30000..=0x3134a
        | 0x31350..=0x33479 => (0xfb80 + (cp >> 15), cp & 0x7fff),
        _ => (0xfbc0 + (cp >> 15), cp & 0x7fff),
    };
    [
        Weight::simple(first * P),
        Weight {
            primary: (rest | 0x8000) * P,
            secondary: 0,
            tertiary: 0,
            variable: false,
        },
    ]
}
impl Order {
    fn reorder(&self, primary: u32) -> u32 {
        let p = primary / P;
        let front = match p {
            0x28ce..=0x2a9f => self.flags & 4 != 0,
            0x2850..=0x28cd => self.flags & 8 != 0,
            0x2ba0..=0x2cdf => self.flags & 32 != 0,
            0x2b67..=0x2b9f => self.flags & 64 != 0,
            0xe000..=0xe080 | 0xfb40..=0xfb86 => self.flags & 16 != 0,
            _ => false,
        };
        if self.flags & 0x7c == 0 || p < 0x2400 || p >= 0xfffd {
            return primary;
        }
        // Put a preferred script immediately before the Latin group,
        // preserving primary order both inside and outside that script.
        if front {
            primary
        } else {
            primary + 0x8000_0000
        }
    }
    fn key(&self, text: &JsString) -> Result<Key, &'static str> {
        const MAX: usize = 2 * 1024 * 1024;
        if text.len() > MAX * 2 {
            return Err("collation input too large");
        }
        // UTS #10, 10.1.2: unpaired UTF-16 surrogates receive implicit
        // weights. Never confuse them with the replacement character.
        let mut points = Vec::new();
        let mut lone = Vec::new();
        if let Some(raw) = text.raw_units() {
            let mut run = String::new();
            for symbol in char::decode_utf16(raw.iter().copied()) {
                match symbol {
                    Ok(c) => run.push(c),
                    Err(error) => {
                        if !run.is_empty() {
                            points.extend(normalize(&run, "NFD")?.chars());
                            run.clear()
                        }
                        lone.push((points.len(), u32::from(error.unpaired_surrogate())));
                        points.push('\u{fffd}');
                    }
                }
            }
            points.extend(normalize(&run, "NFD")?.chars());
        } else {
            points.extend(normalize(text, "NFD")?.chars())
        }
        let mut lone = lone.into_iter().peekable();
        if points.len() > MAX {
            return Err("collation input too large");
        }
        let mut result = Key::default();
        let mut shifted = false;
        let mut budget = 4096 + points.len() * 64;
        let mut start = 0;
        while start < points.len() {
            let c = points[start];
            if self.numeric && table::digit(c).is_some() {
                shifted = false;
                let mut end = start + 1;
                while end < points.len() && table::digit(points[end]).is_some() {
                    end += 1
                }
                while start + 1 < end && table::digit(points[start]) == Some(0) {
                    start += 1
                }
                // Compare decimal runs by significant length, then digits.
                // Leading zeroes have no effect, even beyond u128 precision.
                result
                    .primary
                    .extend([0x2278 * P - 1, (end - start) as u32]);
                result.primary.extend(
                    points[start..end]
                        .iter()
                        .map(|&c| table::digit(c).unwrap() + 1),
                );
                start = end;
                continue;
            }
            let mut found = None;
            for layer in &self.layers {
                layer.lookup(&points[start..], &mut budget, &mut found)
            }
            if budget == 0 {
                return Err("too many combining marks");
            }
            let mut emit = |weight: Weight| {
                let Weight {
                    primary: p,
                    secondary: s,
                    tertiary: t,
                    variable,
                } = weight;
                if self.ignore {
                    if p != 0 {
                        shifted = variable
                    }
                    if shifted {
                        #[cfg(test)]
                        if self.shifted_test && p != 0 {
                            result.quaternary.push(p)
                        }
                        return;
                    }
                }
                #[cfg(test)]
                if self.shifted_test && (p != 0 || s != 0 || t != 0) {
                    result.quaternary.push(u32::MAX)
                }
                if p != 0 {
                    result.primary.push(self.reorder(p))
                }
                if s != 0 && matches!(self.sensitivity, "accent" | "variant") {
                    result.secondary.push(s)
                }
                if self.sensitivity == "case" && p != 0 {
                    let upper = c.is_uppercase();
                    result
                        .tertiary
                        .push(if upper == (self.case_first == "upper") {
                            1
                        } else {
                            2
                        })
                } else if self.sensitivity == "variant" && t != 0 {
                    let upper = self.case_first == "upper";
                    let t = if upper && t / T >= 8 && t / T <= 12 {
                        t - 7 * T
                    } else if upper && t < 8 * T {
                        t + 6 * T
                    } else {
                        t
                    };
                    result.tertiary.push(t)
                }
            };
            if let Some((_, unit)) = lone.next_if(|(i, _)| *i == start) {
                for w in implicit(unit) {
                    emit(w)
                }
                start += 1;
            } else if let Some(m) = found {
                let n = m.consume(&mut points[start..]);
                m.entry.weights(emit);
                start += n;
            } else {
                for w in implicit(c as u32) {
                    emit(w)
                }
                start += 1;
            }
            if result.primary.len() > MAX
                || result.secondary.len() > MAX
                || result.tertiary.len() > MAX
            {
                return Err("collation key too large");
            }
        }
        if self.flags & 1 != 0 {
            result.secondary.reverse()
        }
        Ok(result)
    }
    pub fn compare(&self, a: &JsString, b: &JsString) -> Result<Ordering, &'static str> {
        if a == b {
            return Ok(Ordering::Equal);
        }
        Ok(self.key(a)?.cmp(&self.key(b)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "FERRUM_UCA points to extracted CLDR CollationTest_CLDR_*_SHORT.txt files"]
    fn cldr_root_order() {
        let dir = std::path::PathBuf::from(std::env::var_os("FERRUM_UCA").unwrap());
        let mut failures = 0;
        for kind in ["NON_IGNORABLE", "SHIFTED"] {
            let data =
                std::fs::read_to_string(dir.join(format!("CollationTest_CLDR_{kind}_SHORT.txt")))
                    .unwrap();
            let order = Order {
                sensitivity: "variant",
                ignore: kind == "SHIFTED",
                numeric: false,
                case_first: "false",
                layers: vec![Layer::root()],
                flags: 0,
                shifted_test: kind == "SHIFTED",
            };
            let mut before = Key::default();
            let mut previous = "";
            let mut count = 0;
            let mut failed = 0;
            for row in data
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.starts_with('#'))
            {
                let mut units = Vec::new();
                for piece in row.split_ascii_whitespace() {
                    let point = u32::from_str_radix(piece, 16).unwrap();
                    if let Some(c) = char::from_u32(point) {
                        units.extend_from_slice(c.encode_utf16(&mut [0; 2]))
                    } else {
                        units.push(u16::try_from(point).unwrap())
                    }
                }
                let text = JsString::from_units(&units);
                let next = order.key(&text).unwrap();
                if before > next {
                    if failed < 12 {
                        eprintln!("{previous} > {row}")
                    }
                    failed += 1;
                }
                count += 1;
                previous = row;
                before = next
            }
            eprintln!("{kind} checked {count} rows, {failed} out of order");
            assert!(count > 200000);
            failures += failed;
        }
        assert_eq!(failures, 0);
    }
}
