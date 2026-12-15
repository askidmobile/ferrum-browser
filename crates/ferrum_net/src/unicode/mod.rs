//! Unicode 18.0 normalization and domain name processing. Tables are generated
//! offline by tools/unicode_tables.py. See data/LICENSE.txt for Unicode terms.
pub mod breaks;
mod idna;
mod punycode;
pub(crate) use idna::to_ascii;

const PROPS: &[u8] = include_bytes!("data/properties.bin");
const SEQUENCES: &[u8] = include_bytes!("data/sequences.bin");
const DECOMP: &[u8] = include_bytes!("data/decomposition.bin");
const COMPOSE: &[u8] = include_bytes!("data/composition.bin");

fn word(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap())
}
fn range_value(table: &[u8], cp: char) -> u32 {
    let (records, _) = table.as_chunks::<8>();
    let after = records.partition_point(|p| word(p, 0) <= cp as u32);
    word(&records[after - 1], 4)
}

/// Canonical combining class from the shared UCD 18 property table.
pub fn combining_class(c:char)->u8 {
    if c.is_ascii(){0}else{properties(c)as u8}
}

fn properties(c: char) -> u32 {
    range_value(PROPS, c)
}
fn sequence(packed: u32) -> impl Iterator<Item = char> {
    let at = (packed & 0xff_ffff) as usize * 4;
    let n = ((packed >> 24) & 127) as usize;
    (0..n).map(move |i| char::from_u32(word(SEQUENCES, at + 4 * i)).unwrap())
}

// UAX #15 section 3.12 in the Unicode core specification. Hangul syllables
// can be decomposed and recomposed arithmetically without a lookup table.
const S: u32 = 0xac00;
const L: u32 = 0x1100;
const V: u32 = 0x1161;
const T: u32 = 0x11a7;
const NC: u32 = 21 * 28;
const SC: u32 = 19 * NC;

fn decompose(c: char, compat: bool, out: &mut Vec<(char, u8)>) -> Option<()> {
    if out.len() >= 16 * 1024 * 1024 {
        return None;
    }
    if c.is_ascii() {
        out.push((c, 0));
        return Some(());
    }
    let index = (c as u32).wrapping_sub(S);
    if index < SC {
        out.push((char::from_u32(L + index / NC)?, 0));
        out.push((char::from_u32(V + (index % NC) / 28)?, 0));
        if index % 28 != 0 {
            out.push((char::from_u32(T + index % 28)?, 0));
        }
        return Some(());
    }
    let (records, _) = DECOMP.as_chunks::<8>();
    if let Ok(i) = records.binary_search_by_key(&(c as u32), |r| word(r, 0)) {
        let value = word(&records[i], 4);
        if compat || value >> 31 == 0 {
            for sub in sequence(value) {
                decompose(sub, compat, out)?;
            }
            return Some(());
        }
    }
    out.push((c, properties(c) as u8));
    Some(())
}

fn compose(a: char, b: char) -> Option<char> {
    let (a, b) = (a as u32, b as u32);
    if a.wrapping_sub(L) < 19 && b.wrapping_sub(V) < 21 {
        return char::from_u32(S + (a - L) * NC + (b - V) * 28);
    }
    if a.wrapping_sub(S) < SC && (a - S) % 28 == 0 && (T + 1..T + 28).contains(&b) {
        return char::from_u32(a + (b - T));
    }
    if b < 0x300 {
        return None;
    }
    let (records, _) = COMPOSE.as_chunks::<12>();
    let i = records
        .binary_search_by_key(&(a, b), |r| (word(r, 0), word(r, 4)))
        .ok()?;
    char::from_u32(word(&records[i], 8))
}

/// UAX #15 normalization. Invalid form and excessive expansion are errors.
pub fn normalize(input: &str, form: &str) -> Result<String, &'static str> {
    let (compat, recombine) = match form {
        "NFC" => (false, true),
        "NFD" => (false, false),
        "NFKC" => (true, true),
        "NFKD" => (true, false),
        _ => return Err("Invalid normalization form"),
    };
    if input.is_ascii() {
        return Ok(input.to_owned());
    }
    let mut points = Vec::with_capacity(input.len().min(65536));
    for c in input.chars() {
        decompose(c, compat, &mut points).ok_or("Normalization result too large")?;
    }
    // Canonical ordering must be stable on equal combining classes. Sorting
    // each run also bounds runtime for long sequences of non-starters.
    for run in points.split_mut(|&(_, class)| class == 0) {
        if run.len() > 1 {
            run.sort_by_key(|&(_, class)| class);
        }
    }
    let mut used = 0;
    let mut starter = None::<usize>;
    let mut last = 0;
    for i in 0..points.len() {
        let (c, class) = points[i];
        if recombine
            && (last == 0 || last < class)
            && let Some(j) = starter
            && let Some(combined) = compose(points[j].0, c)
        {
            points[j].0 = combined;
            continue;
        }
        if class == 0 {
            starter = Some(used);
        }
        last = class;
        points[used] = (c, class);
        used += 1;
    }
    Ok(points[..used].iter().map(|p| p.0).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canonical_and_compatibility() {
        assert_eq!(normalize("е\u{308}ж", "NFC"), Ok("ёж".into()));
        assert_eq!(
            normalize("ガ한", "NFD"),
            Ok("カ\u{3099}\u{1112}\u{1161}\u{11ab}".into())
        );
        assert_eq!(normalize("ﬀ３", "NFKC"), Ok("ff3".into()));
        assert!(normalize("x", "nfc").is_err());
    }

    #[test]
    #[ignore = "Set UNICODE_NORMALIZATION_TEST to Unicode 18.0.0 NormalizationTest.txt"]
    fn normalization_conformance() {
        let path = std::env::var("UNICODE_NORMALIZATION_TEST").unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        let mut count = 0;
        for (i, line) in text.lines().enumerate() {
            let row = line.split('#').next().unwrap().trim();
            if row.is_empty() || row.starts_with('@') {
                continue;
            }
            let inputs: Vec<String> = row
                .split(';')
                .take(5)
                .map(|s| {
                    s.split_whitespace()
                        .map(|n| char::from_u32(u32::from_str_radix(n, 16).unwrap()).unwrap())
                        .collect()
                })
                .collect();
            for (form, expected) in [
                ("NFC", [1, 1, 1, 3, 3]),
                ("NFD", [2, 2, 2, 4, 4]),
                ("NFKC", [3; 5]),
                ("NFKD", [4; 5]),
            ] {
                for (input, idx) in inputs.iter().zip(expected) {
                    assert_eq!(
                        normalize(input, form).unwrap(),
                        inputs[idx],
                        "{form} at line {}",
                        i + 1
                    );
                    count += 1;
                }
            }
        }
        assert!(count > 350000);
        println!("UAX #15: {count} checks passed");
    }
}
