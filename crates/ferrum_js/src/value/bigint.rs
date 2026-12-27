//! ECMAScript BigInt. Canonical sign + little-endian magnitude, shared on
//! clones and across structured-clone snapshots. No lossy Number round trips.
use std::cmp::Ordering;
use std::fmt;
use std::sync::Arc;

// Bound both allocations from an untrusted shift count and the quadratic
// work of division, multiplication and non-binary radix conversions.
pub(crate) const MAX_BITS: usize = 1 << 18;
const WORDS: usize = MAX_BITS / 32;
const TOO_BIG: &str = "RangeError: Maximum BigInt size exceeded";
const INVALID: &str = "SyntaxError: Cannot convert string to a BigInt";
type Fallible<T> = Result<T, &'static str>;

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct BigInt {
    negative: bool,
    words: Arc<Vec<u32>>,
}

impl ferrum_platform::ipc::Wire for BigInt {
    fn write(&self,out:&mut ferrum_platform::ipc::Encoder)->ferrum_platform::ipc::Result<()> {
        self.negative.write(out)?;
        self.words.write(out)
    }
    fn read(input:&mut ferrum_platform::ipc::Decoder<'_>)->ferrum_platform::ipc::Result<Self> {
        Self::checked(input.read()?,input.read()?).map_err(|_|ferrum_platform::ipc::invalid())
    }
}

fn trim(v: &mut Vec<u32>) {
    while v.last() == Some(&0) {
        v.pop();
    }
}
fn compare(a: &[u32], b: &[u32]) -> Ordering {
    a.len()
        .cmp(&b.len())
        .then_with(|| a.iter().rev().cmp(b.iter().rev()))
}
fn plus_one(a: &mut Vec<u32>) {
    for limb in a.iter_mut() {
        let (n, c) = limb.overflowing_add(1);
        *limb = n;
        if !c {
            return;
        }
    }
    a.push(1);
}
fn sub(a: &[u32], b: &[u32]) -> Vec<u32> {
    debug_assert!(compare(a, b) != Ordering::Less);
    let mut out = Vec::with_capacity(a.len());
    let mut borrow = 0i64;
    for (i, x) in a.iter().enumerate() {
        let n = *x as i64 - b.get(i).copied().unwrap_or(0) as i64 + borrow;
        out.push(n as u32);
        borrow = n >> 32;
    }
    out
}
fn div_small(a: &mut Vec<u32>, d: u32) -> u32 {
    let mut rem = 0u64;
    for limb in a.iter_mut().rev() {
        let x = (rem << 32) | *limb as u64;
        *limb = (x / d as u64) as u32;
        rem = x % d as u64;
    }
    trim(a);
    rem as u32
}
fn chunk(radix: u32) -> (usize, u32) {
    let mut n = 1;
    let mut m = radix;
    while let Some(next) = m.checked_mul(radix) {
        n += 1;
        m = next;
    }
    (n, m)
}
fn shl(a: &[u32], n: usize) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len() + n / 32 + 1);
    out.resize(n / 32, 0);
    let mut carry = 0u64;
    for &word in a {
        let value = ((word as u64) << (n % 32)) | carry;
        out.push(value as u32);
        carry = value >> 32;
    }
    if carry != 0 {
        out.push(carry as u32);
    }
    out
}
fn shr(a: &[u32], n: usize) -> Vec<u32> {
    let mut v = a.get(n / 32..).unwrap_or(&[]).to_vec();
    if n % 32 != 0 {
        let mut carry = 0;
        for limb in v.iter_mut().rev() {
            let x = *limb;
            *limb = (x >> (n % 32)) | carry;
            carry = x << (32 - n % 32);
        }
    }
    trim(&mut v);
    v
}

impl BigInt {
    /// Canonical `(negative, little-endian limbs)` view for the AST wire codec.
    pub(crate) fn wire_limbs(&self) -> (bool, &[u32]) {
        (self.negative, self.words.as_slice())
    }

    /// Rebuilds a BigInt from wire limbs with the same canonicalisation and
    /// size bound as every parser-produced value (`negative && !zero`, trimmed).
    pub(crate) fn from_wire_limbs(negative: bool, words: Vec<u32>) -> Fallible<Self> {
        Self::checked(negative, words)
    }

    pub(crate) fn estimated_heap_bytes(&self) -> usize {
        // Arc header + Vec<u32> struct + limb backing capacity + allocator overhead.
        64usize.saturating_add(self.words.capacity().saturating_mul(std::mem::size_of::<u32>()))
    }

    fn new(negative: bool, mut words: Vec<u32>) -> Self {
        trim(&mut words);
        if words.capacity() > words.len().saturating_mul(2).max(8) {
            words.shrink_to_fit();
        }
        Self {
            negative: negative && !words.is_empty(),
            words: Arc::new(words),
        }
    }
    fn checked(negative: bool, words: Vec<u32>) -> Fallible<Self> {
        let n = Self::new(negative, words);
        if n.words.len() > WORDS {
            Err(TOO_BIG)
        } else {
            Ok(n)
        }
    }
    pub(crate) fn unsigned(n: u64) -> Self {
        Self::new(false, vec![n as u32, (n >> 32) as u32])
    }
    /// Exact conversion for bounded host quantities such as epoch nanoseconds.
    pub(crate) fn from_i128(n: i128) -> Self {
        let mut words = Vec::with_capacity(4);
        let mut value = n.unsigned_abs();
        while value != 0 {
            words.push(value as u32);
            value >>= 32;
        }
        Self::new(n < 0, words)
    }
    pub(crate) fn as_i128(&self) -> Option<i128> {
        if self.words.len() > 4 {return None;}
        let n = self.words.iter().rev().fold(0u128, |v, &word| (v << 32) | u128::from(word));
        if self.negative && n == 1 << 127 {return Some(i128::MIN);}
        let magnitude = i128::try_from(n).ok()?;
        Some(if self.negative {-magnitude} else {magnitude})
    }
    pub(crate) fn signed(n: i64) -> Self {
        let mut i = Self::unsigned(n.unsigned_abs());
        i.negative = n < 0;
        i
    }
    pub(crate) fn zero(&self) -> bool {
        self.words.is_empty()
    }
    pub(crate) fn bits(&self) -> usize {
        self.words
            .last()
            .map_or(0, |w| self.words.len() * 32 - w.leading_zeros() as usize)
    }
    fn bit(&self, i: usize) -> bool {
        self.words
            .get(i / 32)
            .is_some_and(|w| w & (1 << (i % 32)) != 0)
    }
    fn any_below(&self, bits: usize) -> bool {
        self.words.iter().take(bits / 32).any(|x| *x != 0)
            || (bits % 32 != 0
                && self
                    .words
                    .get(bits / 32)
                    .is_some_and(|w| w & ((1 << (bits % 32)) - 1) != 0))
    }
    fn low(&self) -> u64 {
        self.words.first().copied().unwrap_or(0) as u64
            | ((self.words.get(1).copied().unwrap_or(0) as u64) << 32)
    }
    pub(crate) fn modulo64(&self) -> u64 {
        if self.negative {
            self.low().wrapping_neg()
        } else {
            self.low()
        }
    }
    pub(crate) fn negated(&self) -> Self {
        Self {
            negative: !self.negative && !self.zero(),
            words: self.words.clone(),
        }
    }
    pub(crate) fn parse(input: &str) -> Fallible<Self> {
        let text =
            input.trim_matches(|c: char| c == '\u{feff}' || c.is_whitespace() && c != '\u{85}');
        if text.is_empty() {
            return Ok(Self::unsigned(0));
        }
        let (digits, radix, negative) = match text.as_bytes() {
            [b'0', b'x' | b'X', ..] => (&text[2..], 16, false),
            [b'0', b'o' | b'O', ..] => (&text[2..], 8, false),
            [b'0', b'b' | b'B', ..] => (&text[2..], 2, false),
            [b'-' | b'+', ..] => (&text[1..], 10, text.starts_with('-')),
            _ => (text, 10, false),
        };
        if digits.is_empty() || !digits.bytes().all(|c| (c as char).is_digit(radix)) {
            return Err(INVALID);
        }
        let significant = digits.trim_start_matches('0');
        let n = Self::parse_digits(significant, radix)?;
        Ok(if negative { n.negated() } else { n })
    }
    pub(crate) fn parse_digits(digits: &str, radix: u32) -> Fallible<Self> {
        if digits.is_empty() {
            return Ok(Self::unsigned(0));
        }
        if digits.len() > MAX_BITS {
            return Err(TOO_BIG);
        }
        let mut words = Vec::new();
        if radix.is_power_of_two() {
            let step = radix.trailing_zeros() as usize;
            if (digits.len() - 1) * step >= MAX_BITS {
                return Err(TOO_BIG);
            }
            let mut bits = 0;
            let mut acc = 0u64;
            for c in digits.bytes().rev() {
                acc |= ((c as char).to_digit(radix).ok_or(INVALID)? as u64) << bits;
                bits += step;
                if bits >= 32 {
                    words.push(acc as u32);
                    acc >>= 32;
                    bits -= 32;
                }
            }
            if acc != 0 {
                words.push(acc as u32);
            }
        } else {
            let (k, m) = chunk(radix);
            let mut left = digits;
            let mut size = (digits.len() - 1) % k + 1;
            while !left.is_empty() {
                let x = u32::from_str_radix(&left[..size], radix).map_err(|_| INVALID)?;
                left = &left[size..];
                size = k;
                let mut carry = x as u64;
                for w in &mut words {
                    let t = (*w as u64) * (m as u64) + carry;
                    *w = t as u32;
                    carry = t >> 32;
                }
                if carry != 0 {
                    words.push(carry as u32);
                }
                if words.len() > WORDS {
                    return Err(TOO_BIG);
                }
            }
        }
        Self::checked(false, words)
    }
    pub(crate) fn radix(&self, radix: u32) -> String {
        debug_assert!((2..=36).contains(&radix));
        if self.zero() {
            return String::from("0");
        }
        let digit = |n| char::from_digit(n, radix).unwrap() as u8;
        let mut out = Vec::new();
        if radix.is_power_of_two() {
            let step = radix.trailing_zeros() as usize;
            let mut queued = 0;
            let mut acc = 0u64;
            for w in self.words.iter() {
                acc |= (*w as u64) << queued;
                queued += 32;
                while queued >= step {
                    out.push(digit((acc as u32) & (radix - 1)));
                    acc >>= step;
                    queued -= step;
                }
            }
            if acc != 0 {
                out.push(digit(acc as u32));
            }
            while out.last() == Some(&b'0') {
                out.pop();
            }
        } else {
            let (k, m) = chunk(radix);
            let mut words = (*self.words).clone();
            while !words.is_empty() {
                let mut rem = div_small(&mut words, m);
                for _ in 0..k {
                    out.push(digit(rem % radix));
                    rem /= radix;
                    if rem == 0 && words.is_empty() {
                        break;
                    }
                }
            }
        }
        if self.negative {
            out.push(b'-');
        }
        out.reverse();
        String::from_utf8(out).unwrap()
    }

    pub(crate) fn from_number(n: f64) -> Fallible<Self> {
        if !n.is_finite() || n.trunc() != n {
            return Err("RangeError: Number is not an integer");
        }
        if n == 0.0 {
            return Ok(Self::unsigned(0));
        }
        let raw = n.to_bits();
        let exponent = ((raw >> 52) & 0x7ff) as i32 - 1023;
        let mantissa = (raw & ((1u64 << 52) - 1)) | 1u64 << 52;
        let a = Self::unsigned(mantissa);
        let words = if exponent >= 52 {
            shl(&a.words, (exponent - 52) as usize)
        } else {
            shr(&a.words, (52 - exponent) as usize)
        };
        Ok(Self::new(n < 0., words))
    }
    pub(crate) fn number(&self) -> f64 {
        let bits = self.bits();
        let pos = if bits <= 53 {
            self.low() as f64
        } else if bits > 1024 {
            f64::INFINITY
        } else {
            let drop = bits - 53;
            let high = shr(&self.words, drop);
            let mut mantissa = high[0] as u64 | ((high[1] as u64) << 32);
            // Round once, to the nearest IEEE 754 value, ties to even. A
            // carry into bit 53 advances the biased exponent automatically.
            if self.bit(drop - 1) && (mantissa & 1 != 0 || self.any_below(drop - 1)) {
                mantissa += 1;
            }
            f64::from_bits((((bits + 1021) as u64) << 52) + mantissa)
        };
        if self.negative { -pos } else { pos }
    }
    pub(crate) fn compare_number(&self, n: f64) -> Option<Ordering> {
        if n.is_nan() {
            return None;
        }
        if n.is_infinite() {
            return Some(if n.is_sign_positive() {
                Ordering::Less
            } else {
                Ordering::Greater
            });
        }
        if self.bits() <= 53 {
            return self.number().partial_cmp(&n);
        }
        let integer = Self::from_number(n.trunc()).ok()?;
        Some(self.cmp(&integer).then_with(|| {
            if n.fract() > 0. {
                Ordering::Less
            } else if n.fract() < 0. {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        }))
    }

    pub(crate) fn add(&self, rhs: &Self) -> Fallible<Self> {
        if self.negative != rhs.negative {
            return Ok(if compare(&self.words, &rhs.words) == Ordering::Less {
                Self::new(rhs.negative, sub(&rhs.words, &self.words))
            } else {
                Self::new(self.negative, sub(&self.words, &rhs.words))
            });
        }
        let len = self.words.len().max(rhs.words.len());
        let mut words = Vec::with_capacity(len + 1);
        let mut carry = 0u64;
        for i in 0..len {
            let x = self.words.get(i).copied().unwrap_or(0) as u64
                + rhs.words.get(i).copied().unwrap_or(0) as u64
                + carry;
            words.push(x as u32);
            carry = x >> 32;
        }
        if carry != 0 {
            words.push(1);
        }
        Self::checked(self.negative, words)
    }
    pub(crate) fn mul(&self, rhs: &Self) -> Fallible<Self> {
        if self.zero() || rhs.zero() {
            return Ok(Self::unsigned(0));
        }
        if self.bits() + rhs.bits() > MAX_BITS + 1 {
            return Err(TOO_BIG);
        }
        let mut out = vec![0u32; self.words.len() + rhs.words.len()];
        for (i, &a) in self.words.iter().enumerate() {
            if a == 0 {
                continue;
            }
            let mut carry = 0u64;
            for (j, &b) in rhs.words.iter().enumerate() {
                let x = (a as u64) * (b as u64) + out[i + j] as u64 + carry;
                out[i + j] = x as u32;
                carry = x >> 32;
            }
            out[i + rhs.words.len()] = carry as u32;
        }
        Self::checked(self.negative != rhs.negative, out)
    }
    pub(crate) fn pow(&self, exponent: &Self) -> Fallible<Self> {
        if exponent.negative {
            return Err("RangeError: BigInt exponent must be non-negative");
        }
        if exponent.zero() {
            return Ok(Self::unsigned(1));
        }
        if self.zero() {
            return Ok(self.clone());
        }
        if self.bits() == 1 {
            return Ok(Self::signed(if self.negative && exponent.bit(0) {
                -1
            } else {
                1
            }));
        }
        if exponent.bits() > 32 || exponent.low() >= MAX_BITS as u64 {
            return Err(TOO_BIG);
        }
        let mut k = exponent.low();
        let mut x = self.clone();
        let mut answer = Self::unsigned(1);
        while k != 0 {
            if k & 1 != 0 {
                answer = answer.mul(&x)?;
            }
            k >>= 1;
            if k != 0 {
                x = x.mul(&x)?;
            }
        }
        Ok(answer)
    }
    pub(crate) fn div_rem(&self, rhs: &Self) -> Fallible<(Self, Self)> {
        if rhs.zero() {
            return Err("RangeError: Division by zero");
        }
        if compare(&self.words, &rhs.words) == Ordering::Less {
            return Ok((Self::unsigned(0), self.clone()));
        }
        let sign = self.negative != rhs.negative;
        if rhs.words.len() == 1 {
            let mut q = (*self.words).clone();
            let rem = div_small(&mut q, rhs.words[0]);
            return Ok((Self::new(sign, q), Self::new(self.negative, vec![rem])));
        }
        // Long division, Knuth algorithm D. Normalizing the divisor makes
        // the quotient estimate from the two highest limbs at most two high.
        const BASE: u64 = 1 << 32;
        let n = rhs.words.len();
        let m = self.words.len() - n;
        let shift = rhs.words[n - 1].leading_zeros() as usize;
        let v = shl(&rhs.words, shift);
        let mut u = shl(&self.words, shift);
        u.resize(self.words.len() + 1, 0);
        let mut q = vec![0; m + 1];
        let head = v[n - 1] as u64;
        for j in (0..=m).rev() {
            let top = ((u[j + n] as u64) << 32) | u[j + n - 1] as u64;
            let mut guess = (top / head).min(BASE - 1);
            let mut left = top - guess * head;
            while left < BASE && guess * v[n - 2] as u64 > (left << 32) + u[j + n - 2] as u64 {
                guess -= 1;
                left += head;
            }
            let mut borrow = 0u64;
            for (i, &limb) in v.iter().enumerate() {
                let product = guess * limb as u64 + borrow;
                let (d, b) = u[j + i].overflowing_sub(product as u32);
                u[j + i] = d;
                borrow = (product >> 32) + b as u64;
            }
            if (u[j + n] as u64) < borrow {
                guess -= 1;
                let mut carry = 0u64;
                for (i, &limb) in v.iter().enumerate() {
                    let sum = limb as u64 + u[i + j] as u64 + carry;
                    u[i + j] = sum as u32;
                    carry = sum >> 32;
                }
            }
            q[j] = guess as u32;
        }
        Ok((
            Self::new(sign, q),
            Self::new(self.negative, shr(&u[..n], shift)),
        ))
    }

    pub(crate) fn shift(&self, by: &Self, left: bool) -> Fallible<Self> {
        if self.zero() || by.zero() {
            return Ok(self.clone());
        }
        let amount = if by.bits() > 32 {
            MAX_BITS
        } else {
            (by.low() as usize).min(MAX_BITS)
        };
        if left != by.negative {
            if self.bits() + amount > MAX_BITS {
                return Err(TOO_BIG);
            }
            Ok(Self::new(self.negative, shl(&self.words, amount)))
        } else if amount >= self.bits() {
            Ok(Self::signed(if self.negative { -1 } else { 0 }))
        } else {
            let mut result = shr(&self.words, amount);
            if self.negative && self.any_below(amount) {
                plus_one(&mut result);
            }
            Ok(Self::new(self.negative, result))
        }
    }
    // Logical operations use two's complement, with infinite sign extension.
    // One extra limb suffices for the sign and a possible outgoing carry.
    fn complement(words: &mut [u32]) {
        let mut carry = true;
        for word in words {
            let (n, c) = (!*word).overflowing_add(carry as u32);
            *word = n;
            carry = c;
        }
    }
    fn twos(&self, len: usize) -> Vec<u32> {
        let mut v = self.words[..self.words.len().min(len)].to_vec();
        v.resize(len, 0);
        if self.negative {
            Self::complement(&mut v);
        }
        v
    }
    pub(crate) fn binary(&self, rhs: &Self, op: fn(u32, u32) -> u32) -> Fallible<Self> {
        let len = self.words.len().max(rhs.words.len()) + 1;
        let mut left = self.twos(len);
        for (word, r) in left.iter_mut().zip(rhs.twos(len)) {
            *word = op(*word, r);
        }
        let negative = left[len - 1] != 0;
        if negative {
            Self::complement(&mut left);
        }
        Self::checked(negative, left)
    }
    pub(crate) fn truncate(&self, bits: u64, signed: bool) -> Fallible<Self> {
        if bits == 0 {
            return Ok(Self::unsigned(0));
        }
        if bits > self.bits() as u64 && (signed || !self.negative) {
            return Ok(self.clone());
        }
        if bits > MAX_BITS as u64 {
            return Err(TOO_BIG);
        }
        let bits = bits as usize;
        let len = bits.div_ceil(32);
        let mut result = self.twos(len);
        let sign = 1u32 << ((bits - 1) % 32);
        let mask = sign | (sign - 1);
        let negative = signed && result[len - 1] & sign != 0;
        if negative {
            Self::complement(&mut result);
        }
        result[len - 1] &= mask;
        Ok(Self::new(negative, result))
    }
}

impl Ord for BigInt {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.negative, other.negative) {
            (false, false) => compare(&self.words, &other.words),
            (true, true) => compare(&other.words, &self.words),
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
        }
    }
}
impl PartialOrd for BigInt {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl fmt::Display for BigInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.radix(10))
    }
}
impl fmt::Debug for BigInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn n(s: &str) -> BigInt {
        BigInt::parse(s).unwrap()
    }

    #[test]
    fn exact_numeric_strings_and_double_rounding() {
        for v in ["", "0x00", "\u{FEFF} -000 \n", "+00", "0o0", "0b0"] {
            assert!(n(v).zero());
        }
        for v in [
            "0o8", "0b2", "_1", "++1", "-0X5", "1.0", "-", "0o", "1e2", "\u{85}0",
        ] {
            assert!(BigInt::parse(v).is_err(), "{v}");
        }
        let k = n("0xffffffffffffffffffffffffffffffff");
        assert_eq!(k.to_string(), u128::MAX.to_string());
        assert_eq!(k.radix(2), "1".repeat(128));
        assert_eq!(k.radix(8), format!("{:o}", u128::MAX));
        for x in [
            1.0,
            -0.,
            -19.,
            2147483648.,
            -9007199254740992.,
            1.7976931348623157e308,
        ] {
            assert_eq!(BigInt::from_number(x).unwrap().number(), x);
        }
        assert_eq!(n("9007199254740993").number(), 9007199254740992.);
        assert_eq!(n("-9007199254740995").number(), -9007199254740996.);
        assert!(
            n("9007199254740993")
                .compare_number(9007199254740992.)
                .unwrap()
                .is_gt()
        );
        assert_eq!(n("1").compare_number(f64::NAN), None);
        assert!(n("-1").compare_number(-1.1).unwrap().is_gt());
    }

    #[test]
    fn signed_bits_shifts_and_extreme_exponents() {
        let p = BigInt::signed;
        for i in -140..=140 {
            let a = p(i);
            let b = p(-131);
            assert_eq!(a.modulo64(), i as u64);
            assert_eq!(a.truncate(8, true).unwrap(), p(i as i8 as i64));
            assert_eq!(a.truncate(8, false).unwrap(), p(i as u8 as i64));
            assert_eq!(a.binary(&b, |a, b| a ^ b).unwrap(), p(i ^ -131));
            assert_eq!(a.shift(&p(-3), true).unwrap(), p(i >> 3));
            assert_eq!(a.shift(&p(-9), false).unwrap(), p(i << 9));
        }
        assert_eq!(
            n("-1").truncate(64, false).unwrap(),
            BigInt::unsigned(u64::MAX)
        );
        let huge = n("9999999999999999999999999999999999999");
        assert!(p(2).pow(&huge).is_err());
        assert!(p(1).shift(&p(MAX_BITS as i64), true).is_err());
        assert_eq!(p(-3).shift(&huge, false).unwrap(), p(-1));
        assert_eq!(p(-1).pow(&huge).unwrap(), p(-1));
        assert_eq!(p(-3).pow(&p(13)).unwrap(), p(-1594323));
        assert!(p(-1).truncate(u64::MAX, false).is_err());
        assert!(p(0).div_rem(&p(0)).is_err());
    }

    #[test]
    fn normalized_division_matches_native_and_reconstructs_large_integers() {
        let mut x = 0x5e7d1234bfe76421u64;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for _ in 0..4000 {
            let a = (((next() as u128) << 64) | next() as u128) as i128;
            let b = ((((next() as u128) << 64) | next() as u128) as i128 >> (next() % 100)) | 1;
            let (q, r) = n(&a.to_string()).div_rem(&n(&b.to_string())).unwrap();
            assert_eq!(q.to_string(), (a / b).to_string());
            assert_eq!(r.to_string(), (a % b).to_string());
        }
        for size in [2, 3, 6, 7, 21, 59, 125, 2049] {
            let b = BigInt::new(false, (0..size).map(|_| next() as u32).collect());
            let q = BigInt::new(false, (0..size).map(|_| next() as u32).collect());
            let r = b.add(&BigInt::signed(-1)).unwrap();
            let a = b.mul(&q).unwrap().add(&r).unwrap();
            assert_eq!(a.div_rem(&b).unwrap(), (q, r));
            assert_eq!(n(&a.to_string()), a);
        }
    }
}
