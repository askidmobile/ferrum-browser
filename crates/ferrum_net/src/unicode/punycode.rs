//! Bootstring parameters and algorithms for RFC 3492 Punycode.
const BASE: u64 = 36;
const INITIAL: u64 = 128;
const BIAS: u64 = 72;

// A safety bound on the quadratic part of Punycode. Web URL parsing
// deliberately does not enforce DNS limits (63 bytes per label).
const MAX_LABEL: usize = 4096;
fn adapt(mut delta: u64, size: u64, first: bool) -> u64 {
    delta /= if first { 700 } else { 2 };
    delta += delta / size;
    let mut k = 0;
    while delta > 455 {
        delta /= 35;
        k += BASE;
    }
    k + BASE * delta / (delta + 38)
}
fn threshold(k: u64, bias: u64) -> u64 {
    k.saturating_sub(bias).clamp(1, 26)
}
fn digit(v: u64) -> char {
    if v < 26 {
        (b'a' + v as u8) as char
    } else {
        (b'0' + (v as u8 - 26)) as char
    }
}

pub(super) fn encode(s: &str) -> Option<String> {
    if s.len() > MAX_LABEL {
        return None;
    }
    let mut out: String = s.chars().filter(char::is_ascii).collect();
    let basic = out.len();
    let mut handled = basic;
    if basic != 0 {
        out.push('-');
    }
    let mut n = INITIAL;
    let mut bias = BIAS;
    let mut delta = 0u64;
    let points: Vec<_> = s.chars().map(|c| c as u64).collect();
    // n is bounded by the Unicode range. The bound on the number of
    // input scalars keeps the product and deltas well within u64.
    while handled < points.len() {
        let m = *points.iter().filter(|&&cp| cp >= n).min()?;
        delta += (m - n) * (handled as u64 + 1);
        n = m;
        for &cp in &points {
            if cp < n {
                delta += 1;
            }
            if cp != n {
                continue;
            }
            let mut q = delta;
            let mut k = BASE;
            loop {
                let t = threshold(k, bias);
                if q < t {
                    break;
                }
                out.push(digit(t + (q - t) % (BASE - t)));
                q = (q - t) / (BASE - t);
                k += BASE;
            }
            out.push(digit(q));
            bias = adapt(delta, handled as u64 + 1, handled == basic);
            delta = 0;
            handled += 1;
        }
        delta += 1;
        n += 1;
    }
    Some(out)
}

pub(super) fn decode(s: &str) -> Option<String> {
    if s.len() > MAX_LABEL || !s.is_ascii() {
        return None;
    }
    let (basic, rest) = s
        .rsplit_once('-')
        .filter(|p| !p.0.is_empty())
        .unwrap_or(("", s));
    let mut points = basic.chars().collect::<Vec<_>>();
    let mut n = INITIAL;
    let mut bias = BIAS;
    let mut i = 0u64;
    let mut bytes = rest.bytes().peekable();
    while bytes.peek().is_some() {
        let old = i;
        let mut weight = 1u64;
        let mut k = BASE;
        loop {
            let b = bytes.next()?.to_ascii_lowercase();
            let d = match b {
                b'a'..=b'z' => b - b'a',
                b'0'..=b'9' => b - b'0' + 26,
                _ => return None,
            } as u64;
            i = i.checked_add(d.checked_mul(weight)?)?;
            if i > 0x10ffff * (MAX_LABEL as u64 + 1) {
                return None;
            }
            let t = threshold(k, bias);
            if d < t {
                break;
            }
            weight = weight.checked_mul(BASE - t)?;
            k += BASE;
        }
        let size = points.len() as u64 + 1;
        bias = adapt(i - old, size, old == 0);
        n += i / size;
        i %= size;
        points.insert(i as usize, char::from_u32(n.try_into().ok()?)?);
        i += 1;
    }
    Some(points.into_iter().collect())
}

#[test]
fn round_trips() {
    for (plain, ascii) in [
        ("пример", "e1afmkfd"),
        ("рф", "p1ai"),
        ("bücher", "bcher-kva"),
        ("例え", "r8jz45g"),
        ("☕", "53h"),
    ] {
        assert_eq!(encode(plain).as_deref(), Some(ascii));
        assert_eq!(decode(ascii).as_deref(), Some(plain));
    }
    assert!(decode(&"9".repeat(90)).is_none());
}
