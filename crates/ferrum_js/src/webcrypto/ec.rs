//! NIST P-256 / P-384: ECDSA (FIPS 186-4, RFC 6979) and ECDH (SP 800-56A).
//!
//! Field and scalar arithmetic use fixed-limb Montgomery multiplication
//! (CIOS) with branch-free carry handling and constant-time selects. Points
//! use the complete projective formulas for `a = -3` from Renes, Costello
//! and Batina, "Complete addition formulas for prime order elliptic curves"
//! (2015), algorithms 4 and 6. Secret scalar multiplication is a fixed 4-bit
//! window over the full scalar width with a constant-time table scan, and
//! inversion is Fermat exponentiation by a fixed public exponent. Only public
//! data (signature verification, key validation, rejection decisions) takes
//! data-dependent branches.
use super::hash::{Hash, Hmac, wipe};
use std::hint::black_box;

/// Failure of an elliptic-curve operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EcError {
    /// Malformed, out-of-range or inconsistent input (point not on the
    /// curve, scalar outside `[1, n-1]`, curve mismatch, bad DER).
    Invalid,
    /// Well-formed input that names an unsupported curve or encoding.
    Unsupported,
    /// The random source reported a failure.
    Rng,
}

/// Supported named curves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Curve {
    P256,
    P384,
}

impl Curve {
    /// Parses a Web Crypto `namedCurve` (case-sensitive, as the spec requires).
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "P-256" => Some(Self::P256),
            "P-384" => Some(Self::P384),
            _ => None,
        }
    }
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::P256 => "P-256",
            Self::P384 => "P-384",
        }
    }
    /// Byte length of a field element, of a scalar, and of each half of a
    /// raw (IEEE P1363) signature.
    pub(crate) fn field_len(self) -> usize {
        match self {
            Self::P256 => 32,
            Self::P384 => 48,
        }
    }
}

// ---------------------------------------------------------------------------
// Limb arithmetic. Limbs are little-endian (`limbs[0]` is least significant).
// ---------------------------------------------------------------------------

#[inline(always)]
const fn adc(a: u64, b: u64, carry: u64) -> (u64, u64) {
    let t = a as u128 + b as u128 + carry as u128;
    (t as u64, (t >> 64) as u64)
}

/// `a - b - borrow` with `borrow` in {0, 1}; returns the new borrow in {0, 1}.
#[inline(always)]
const fn sbb(a: u64, b: u64, borrow: u64) -> (u64, u64) {
    let t = (a as u128).wrapping_sub(b as u128 + borrow as u128);
    (t as u64, ((t >> 64) as u64) & 1)
}

/// `acc + a * b + carry`; cannot overflow 128 bits.
#[inline(always)]
const fn mac(acc: u64, a: u64, b: u64, carry: u64) -> (u64, u64) {
    let t = acc as u128 + (a as u128) * (b as u128) + carry as u128;
    (t as u64, (t >> 64) as u64)
}

/// Expands a bit in {0, 1} into an all-zeros / all-ones mask. The
/// `black_box` barriers keep the optimizer from turning masked selects into
/// branches.
#[inline(always)]
fn mask(bit: u64) -> u64 {
    black_box(0u64.wrapping_sub(black_box(bit)))
}

/// Overwrites secret limb arrays in a way the optimizer may not elide.
fn wipe_limbs<const N: usize>(limbs: &mut [u64; N]) {
    for w in limbs.iter_mut() {
        // SAFETY: `w` is a valid, aligned, exclusive reference.
        unsafe { std::ptr::write_volatile(w, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Returns `b` when `m` is all ones and `a` when `m` is zero.
#[inline(always)]
fn select<const N: usize>(a: &[u64; N], b: &[u64; N], m: u64) -> [u64; N] {
    let mut r = [0u64; N];
    for i in 0..N {
        r[i] = a[i] ^ (m & (a[i] ^ b[i]));
    }
    r
}

/// 1 when `a == b`, 0 otherwise, without branching.
#[inline(always)]
fn word_eq(a: u64, b: u64) -> u64 {
    let x = a ^ b;
    ((x | x.wrapping_neg()) >> 63) ^ 1
}

/// 1 when every limb is zero.
fn is_zero<const N: usize>(a: &[u64; N]) -> u64 {
    let mut acc = 0u64;
    for &w in a {
        acc |= w;
    }
    word_eq(acc, 0)
}

/// 1 when `a < b` (as integers).
fn lt<const N: usize>(a: &[u64; N], b: &[u64; N]) -> u64 {
    let mut borrow = 0;
    for i in 0..N {
        (_, borrow) = sbb(a[i], b[i], borrow);
    }
    borrow
}

/// Big-endian bytes (exactly `8 * N` of them) to limbs.
fn from_be<const N: usize>(bytes: &[u8]) -> [u64; N] {
    debug_assert_eq!(bytes.len(), 8 * N);
    let mut r = [0u64; N];
    let (chunks, _) = bytes.as_chunks::<8>();
    for (i, chunk) in chunks.iter().enumerate() {
        r[N - 1 - i] = u64::from_be_bytes(*chunk);
    }
    r
}

fn to_be<const N: usize>(limbs: &[u64; N]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 * N);
    for w in limbs.iter().rev() {
        out.extend_from_slice(&w.to_be_bytes());
    }
    out
}

const fn limbs_from_hex<const N: usize>(s: &str) -> [u64; N] {
    let b = s.as_bytes();
    assert!(b.len() == 16 * N, "hex constant has the wrong length");
    let mut out = [0u64; N];
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let v = match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            _ => panic!("invalid hex digit"),
        };
        let limb = N - 1 - i / 16;
        out[limb] = (out[limb] << 4) | v as u64;
        i += 1;
    }
    out
}

/// `2x mod m` for `x < m`; compile-time helper (branches are fine here).
const fn const_double_mod<const N: usize>(x: &[u64; N], m: &[u64; N]) -> [u64; N] {
    let mut s = [0u64; N];
    let mut carry = 0;
    let mut i = 0;
    while i < N {
        let (w, c) = adc(x[i], x[i], carry);
        s[i] = w;
        carry = c;
        i += 1;
    }
    let mut d = [0u64; N];
    let mut borrow = 0;
    i = 0;
    while i < N {
        let (w, b) = sbb(s[i], m[i], borrow);
        d[i] = w;
        borrow = b;
        i += 1;
    }
    if carry == 1 || borrow == 0 { d } else { s }
}

/// `x * 2^(64N) mod m` (Montgomery form) at compile time.
const fn const_to_mont<const N: usize>(x: [u64; N], m: &[u64; N]) -> [u64; N] {
    let mut r = x;
    let mut i = 0;
    while i < 64 * N {
        r = const_double_mod(&r, m);
        i += 1;
    }
    r
}

/// An odd modulus `m < 2^(64N)` with Montgomery constants (`R = 2^(64N)`).
#[derive(Clone, Copy)]
struct Modulus<const N: usize> {
    m: [u64; N],
    /// `-m^-1 mod 2^64`.
    neg_inv: u64,
    /// `R mod m`, i.e. 1 in Montgomery form.
    one: [u64; N],
    /// `R^2 mod m`.
    r2: [u64; N],
}

impl<const N: usize> Modulus<N> {
    const fn new(hex: &str) -> Self {
        let m = limbs_from_hex::<N>(hex);
        assert!(m[0] & 1 == 1, "modulus must be odd");
        // Newton iteration doubles the number of correct low bits each step.
        let mut inv = 1u64;
        let mut i = 0;
        while i < 6 {
            inv = inv.wrapping_mul(2u64.wrapping_sub(m[0].wrapping_mul(inv)));
            i += 1;
        }
        let mut unit = [0u64; N];
        unit[0] = 1;
        let one = const_to_mont(unit, &m);
        let r2 = const_to_mont(one, &m);
        Self { m, neg_inv: inv.wrapping_neg(), one, r2 }
    }

    /// Reduces `hi * 2^(64N) + s` (known to be `< 2m`) into `[0, m)`.
    #[inline(always)]
    fn reduce_once(&self, s: &[u64; N], hi: u64) -> [u64; N] {
        let mut d = [0u64; N];
        let mut borrow = 0;
        for i in 0..N {
            (d[i], borrow) = sbb(s[i], self.m[i], borrow);
        }
        let (_, borrow) = sbb(hi, 0, borrow);
        // A final borrow means the value was already below `m`.
        select(&d, s, mask(borrow))
    }

    fn add(&self, a: &[u64; N], b: &[u64; N]) -> [u64; N] {
        let mut s = [0u64; N];
        let mut carry = 0;
        for i in 0..N {
            (s[i], carry) = adc(a[i], b[i], carry);
        }
        self.reduce_once(&s, carry)
    }

    fn sub(&self, a: &[u64; N], b: &[u64; N]) -> [u64; N] {
        let mut d = [0u64; N];
        let mut borrow = 0;
        for i in 0..N {
            (d[i], borrow) = sbb(a[i], b[i], borrow);
        }
        let m = mask(borrow);
        let mut carry = 0;
        for i in 0..N {
            (d[i], carry) = adc(d[i], self.m[i] & m, carry);
        }
        d
    }

    fn neg(&self, a: &[u64; N]) -> [u64; N] {
        self.sub(&[0u64; N], a)
    }

    /// Montgomery product `a * b * R^-1 mod m` (CIOS) for `a, b < m`.
    fn mul(&self, a: &[u64; N], b: &[u64; N]) -> [u64; N] {
        let mut t = [0u64; N];
        let mut t_hi = 0u64;
        for &bi in b.iter() {
            let mut c = 0;
            for j in 0..N {
                (t[j], c) = mac(t[j], a[j], bi, c);
            }
            let (s, top) = adc(t_hi, c, 0);
            let q = t[0].wrapping_mul(self.neg_inv);
            let (_, mut c) = mac(t[0], q, self.m[0], 0);
            for j in 1..N {
                (t[j - 1], c) = mac(t[j], q, self.m[j], c);
            }
            let (s, c2) = adc(s, c, 0);
            t[N - 1] = s;
            t_hi = top + c2;
        }
        self.reduce_once(&t, t_hi)
    }

    fn sqr(&self, a: &[u64; N]) -> [u64; N] {
        self.mul(a, a)
    }

    /// Converts normal form `a < m` into Montgomery form `a * R mod m`.
    fn encode(&self, a: &[u64; N]) -> [u64; N] {
        self.mul(a, &self.r2)
    }

    /// Converts Montgomery form `a * R mod m` back to normal form `a mod m`.
    fn decode(&self, a: &[u64; N]) -> [u64; N] {
        let mut unit = [0u64; N];
        unit[0] = 1;
        self.mul(a, &unit)
    }

    /// `a^e` in Montgomery form. The exponent is public: the sequence of
    /// operations depends on `e` only, never on `a`.
    fn pow(&self, a: &[u64; N], e: &[u64; N]) -> [u64; N] {
        let mut r = self.one;
        for i in (0..N).rev() {
            for bit in (0..64).rev() {
                r = self.sqr(&r);
                if (e[i] >> bit) & 1 == 1 {
                    r = self.mul(&r, a);
                }
            }
        }
        r
    }

    /// Inverse in Montgomery form by Fermat's little theorem (`m` prime);
    /// maps 0 to 0.
    fn inv(&self, a: &[u64; N]) -> [u64; N] {
        let mut e = self.m;
        let mut borrow = 2;
        for w in e.iter_mut() {
            (*w, borrow) = sbb(*w, borrow, 0);
        }
        self.pow(a, &e)
    }
}

// ---------------------------------------------------------------------------
// Curve groups.
// ---------------------------------------------------------------------------

/// Short Weierstrass curve `y^2 = x^3 - 3x + b` of prime order `n`.
struct Group<const N: usize> {
    /// Base field.
    p: Modulus<N>,
    /// Group order (scalar field).
    n: Modulus<N>,
    /// `b` in Montgomery form.
    b: [u64; N],
    /// Generator in Montgomery form.
    gx: [u64; N],
    gy: [u64; N],
}

impl<const N: usize> Group<N> {
    const fn new(p: &str, n: &str, b: &str, gx: &str, gy: &str) -> Self {
        let p = Modulus::new(p);
        Self {
            b: const_to_mont(limbs_from_hex(b), &p.m),
            gx: const_to_mont(limbs_from_hex(gx), &p.m),
            gy: const_to_mont(limbs_from_hex(gy), &p.m),
            n: Modulus::new(n),
            p,
        }
    }
}

const P256: Group<4> = Group::new(
    "ffffffff00000001000000000000000000000000ffffffffffffffffffffffff",
    "ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551",
    "5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604b",
    "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296",
    "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5",
);

const P384: Group<6> = Group::new(
    "fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffeffffffff0000000000000000ffffffff",
    "ffffffffffffffffffffffffffffffffffffffffffffffffc7634d81f4372ddf581a0db248b0a77aecec196accc52973",
    "b3312fa7e23ee7e4988e056be3f82d19181d9c6efe8141120314088f5013875ac656398d8a2ed19d2a85c8edd3ec2aef",
    "aa87ca22be8b05378eb1c71ef320ad746e1d3b628ba79b9859f741e082542a385502f25dbf55296c3a545e3872760ab7",
    "3617de4a96262c6f5d9e98bf9292dc29f8f41dbd289a147ce9da3113b5f0b8c00a60b1ce1d7e819d7a431d7c90ea0e5f",
);

/// Runs `$body` with `$g` bound to the group of `$curve`.
macro_rules! with_group {
    ($curve:expr, $g:ident => $body:expr) => {
        match $curve {
            Curve::P256 => {
                let $g = &P256;
                $body
            }
            Curve::P384 => {
                let $g = &P384;
                $body
            }
        }
    };
}

/// Projective point `(X : Y : Z)` with Montgomery-form coordinates; the
/// identity is `(0 : 1 : 0)`.
#[derive(Clone, Copy)]
struct Point<const N: usize> {
    x: [u64; N],
    y: [u64; N],
    z: [u64; N],
}

impl<const N: usize> Point<N> {
    fn select(a: &Self, b: &Self, m: u64) -> Self {
        Self { x: select(&a.x, &b.x, m), y: select(&a.y, &b.y, m), z: select(&a.z, &b.z, m) }
    }
}

impl<const N: usize> Group<N> {
    fn identity(&self) -> Point<N> {
        Point { x: [0; N], y: self.p.one, z: [0; N] }
    }

    fn generator(&self) -> Point<N> {
        Point { x: self.gx, y: self.gy, z: self.p.one }
    }

    /// Complete addition (RCB 2015, algorithm 4, `a = -3`): correct for all
    /// inputs, including doubling and the identity.
    fn add(&self, a: &Point<N>, b: &Point<N>) -> Point<N> {
        let f = &self.p;
        let xx = f.mul(&a.x, &b.x);
        let yy = f.mul(&a.y, &b.y);
        let zz = f.mul(&a.z, &b.z);
        let xy = f.sub(&f.mul(&f.add(&a.x, &a.y), &f.add(&b.x, &b.y)), &f.add(&xx, &yy));
        let yz = f.sub(&f.mul(&f.add(&a.y, &a.z), &f.add(&b.y, &b.z)), &f.add(&yy, &zz));
        let xz = f.sub(&f.mul(&f.add(&a.x, &a.z), &f.add(&b.x, &b.z)), &f.add(&xx, &zz));
        let bzz = f.sub(&xz, &f.mul(&self.b, &zz));
        let bzz3 = f.add(&f.add(&bzz, &bzz), &bzz);
        let yy_m = f.sub(&yy, &bzz3);
        let yy_p = f.add(&yy, &bzz3);
        let zz3 = f.add(&f.add(&zz, &zz), &zz);
        let bxz = f.sub(&f.mul(&self.b, &xz), &f.add(&zz3, &xx));
        let bxz3 = f.add(&f.add(&bxz, &bxz), &bxz);
        let xx3_m_zz3 = f.sub(&f.add(&f.add(&xx, &xx), &xx), &zz3);
        Point {
            x: f.sub(&f.mul(&yy_p, &xy), &f.mul(&yz, &bxz3)),
            y: f.add(&f.mul(&yy_p, &yy_m), &f.mul(&xx3_m_zz3, &bxz3)),
            z: f.add(&f.mul(&yy_m, &yz), &f.mul(&xy, &xx3_m_zz3)),
        }
    }

    /// Complete doubling (RCB 2015, algorithm 6, `a = -3`).
    fn double(&self, a: &Point<N>) -> Point<N> {
        let f = &self.p;
        let mut t0 = f.sqr(&a.x);
        let t1 = f.sqr(&a.y);
        let mut t2 = f.sqr(&a.z);
        let mut t3 = f.mul(&a.x, &a.y);
        t3 = f.add(&t3, &t3);
        let mut z3 = f.mul(&a.x, &a.z);
        z3 = f.add(&z3, &z3);
        let mut y3 = f.mul(&self.b, &t2);
        y3 = f.sub(&y3, &z3);
        let mut x3 = f.add(&y3, &y3);
        y3 = f.add(&x3, &y3);
        x3 = f.sub(&t1, &y3);
        y3 = f.add(&t1, &y3);
        y3 = f.mul(&x3, &y3);
        x3 = f.mul(&x3, &t3);
        t3 = f.add(&t2, &t2);
        t2 = f.add(&t2, &t3);
        z3 = f.mul(&self.b, &z3);
        z3 = f.sub(&z3, &t2);
        z3 = f.sub(&z3, &t0);
        t3 = f.add(&z3, &z3);
        z3 = f.add(&z3, &t3);
        t3 = f.add(&t0, &t0);
        t0 = f.add(&t3, &t0);
        t0 = f.sub(&t0, &t2);
        t0 = f.mul(&t0, &z3);
        y3 = f.add(&y3, &t0);
        t0 = f.mul(&a.y, &a.z);
        t0 = f.add(&t0, &t0);
        z3 = f.mul(&t0, &z3);
        x3 = f.sub(&x3, &z3);
        z3 = f.mul(&t0, &t1);
        z3 = f.add(&z3, &z3);
        z3 = f.add(&z3, &z3);
        Point { x: x3, y: y3, z: z3 }
    }

    /// `k * P` for a big-endian scalar of exactly `8 * N` bytes. Constant
    /// time in `k`: fixed 4-bit windows over the full width, and every table
    /// entry is read for each window.
    fn mul(&self, pt: &Point<N>, k: &[u8]) -> Point<N> {
        debug_assert_eq!(k.len(), 8 * N);
        let mut table = [self.identity(); 16];
        table[1] = *pt;
        for i in 2..16 {
            table[i] = if i % 2 == 0 { self.double(&table[i / 2]) } else { self.add(&table[i - 1], pt) };
        }
        let mut acc = self.identity();
        for &byte in k {
            for nibble in [byte >> 4, byte & 0x0f] {
                for _ in 0..4 {
                    acc = self.double(&acc);
                }
                let mut t = table[0];
                for (i, entry) in table.iter().enumerate().skip(1) {
                    t = Point::select(&t, entry, mask(word_eq(i as u64, nibble as u64)));
                }
                acc = self.add(&acc, &t);
            }
        }
        acc
    }

    /// Affine coordinates (normal form), or `None` for the identity. Whether
    /// a result is the identity is a public outcome.
    fn to_affine(&self, pt: &Point<N>) -> Option<([u64; N], [u64; N])> {
        let f = &self.p;
        let zinv = f.inv(&pt.z);
        if is_zero(&pt.z) == 1 {
            return None;
        }
        Some((f.decode(&f.mul(&pt.x, &zinv)), f.decode(&f.mul(&pt.y, &zinv))))
    }

    /// `x^3 - 3x + b` for Montgomery-form `x`.
    fn rhs(&self, x: &[u64; N]) -> [u64; N] {
        let f = &self.p;
        let x3 = f.mul(&f.sqr(x), x);
        let tx = f.add(&f.add(x, x), x);
        f.add(&f.sub(&x3, &tx), &self.b)
    }

    /// Validates normal-form affine coordinates (both `< p`, on the curve).
    fn point_from_affine(&self, x: &[u64; N], y: &[u64; N]) -> Option<Point<N>> {
        let f = &self.p;
        if lt(x, &f.m) == 0 || lt(y, &f.m) == 0 {
            return None;
        }
        let xm = f.encode(x);
        let ym = f.encode(y);
        if f.sqr(&ym) != self.rhs(&xm) {
            return None;
        }
        Some(Point { x: xm, y: ym, z: f.one })
    }

    /// Recovers `y` from `x` and its parity (SEC 1 section 2.3.4). Both
    /// curves have `p = 3 (mod 4)`, so `sqrt(a) = a^((p+1)/4)`.
    fn decompress(&self, x: &[u64; N], odd: bool) -> Option<[u64; N]> {
        let f = &self.p;
        if lt(x, &f.m) == 0 {
            return None;
        }
        let rhs = self.rhs(&f.encode(x));
        let mut e = [0u64; N];
        let mut carry = 1;
        for i in 0..N {
            (e[i], carry) = adc(f.m[i], 0, carry);
        }
        for i in 0..N {
            let next = if i + 1 < N { e[i + 1] } else { carry };
            e[i] = (e[i] >> 2) | (next << 62);
        }
        let mut y = f.pow(&rhs, &e);
        if f.sqr(&y) != rhs {
            return None;
        }
        if (f.decode(&y)[0] & 1 == 1) != odd {
            y = f.neg(&y);
        }
        let y = f.decode(&y);
        if (y[0] & 1 == 1) != odd {
            return None;
        }
        Some(y)
    }

    /// `bits2int(h) mod n` (RFC 6979 section 2.3.2; `qlen = 64N`).
    fn hash_to_scalar(&self, h: &[u8]) -> [u64; N] {
        self.n.reduce_once(&bits2int::<N>(h), 0)
    }

    /// One ECDSA signing attempt with nonce `k` in `[1, n-1]`; `None` when
    /// `r` or `s` is zero.
    fn sign_with_k(&self, k: &[u64; N], e: &[u64; N], d: &[u64; N]) -> Option<Vec<u8>> {
        let n = &self.n;
        let mut kb = to_be(k);
        let rp = self.mul(&self.generator(), &kb);
        wipe(&mut kb);
        let (x, _) = self.to_affine(&rp)?;
        // x < p < 2n, so a single conditional subtraction reduces it.
        let r = n.reduce_once(&x, 0);
        if is_zero(&r) == 1 {
            return None;
        }
        let mut k_mont = n.encode(k);
        let mut kinv = n.inv(&k_mont);
        wipe_limbs(&mut k_mont);
        let mut d_mont = n.encode(d);
        let mut rd = n.mul(&n.encode(&r), &d_mont);
        wipe_limbs(&mut d_mont);
        let s = n.decode(&n.mul(&kinv, &n.add(&n.encode(e), &rd)));
        wipe_limbs(&mut kinv);
        wipe_limbs(&mut rd);
        if is_zero(&s) == 1 {
            return None;
        }
        let mut sig = to_be(&r);
        sig.extend_from_slice(&to_be(&s));
        Some(sig)
    }

    /// ECDSA verification over public data (variable time is acceptable).
    fn verify(&self, q: &Point<N>, h: &[u8], sig: &[u8]) -> bool {
        let len = 8 * N;
        if sig.len() != 2 * len {
            return false;
        }
        let n = &self.n;
        let r = from_be::<N>(&sig[..len]);
        let s = from_be::<N>(&sig[len..]);
        if is_zero(&r) == 1 || is_zero(&s) == 1 || lt(&r, &n.m) == 0 || lt(&s, &n.m) == 0 {
            return false;
        }
        let e = self.hash_to_scalar(h);
        let w = n.inv(&n.encode(&s));
        let u1 = n.decode(&n.mul(&n.encode(&e), &w));
        let u2 = n.decode(&n.mul(&n.encode(&r), &w));
        let sum = self.add(&self.mul(&self.generator(), &to_be(&u1)), &self.mul(q, &to_be(&u2)));
        match self.to_affine(&sum) {
            Some((x, _)) => n.reduce_once(&x, 0) == r,
            None => false,
        }
    }

    /// 1 when the big-endian scalar is in `[1, n-1]`, computed without
    /// secret-dependent branches.
    fn scalar_in_range(&self, d: &[u64; N]) -> u64 {
        lt(d, &self.n.m) & (is_zero(d) ^ 1)
    }
}

/// RFC 6979 `bits2int` for `qlen = 64N`: keep the leftmost `qlen` bits, or
/// left-pad shorter input with zeros.
fn bits2int<const N: usize>(h: &[u8]) -> [u64; N] {
    let len = 8 * N;
    if h.len() >= len {
        from_be(&h[..len])
    } else {
        let mut buf = vec![0u8; len];
        buf[len - h.len()..].copy_from_slice(h);
        let r = from_be(&buf);
        wipe(&mut buf);
        r
    }
}

// ---------------------------------------------------------------------------
// Keys.
// ---------------------------------------------------------------------------

/// ECDSA / ECDH private key: a big-endian scalar `d` in `[1, n-1]` of
/// exactly `field_len` bytes. The scalar is wiped on drop.
#[derive(Clone)]
pub(crate) struct PrivateKey {
    curve: Curve,
    d: Vec<u8>,
}

impl Drop for PrivateKey {
    fn drop(&mut self) {
        wipe(&mut self.d);
    }
}

impl std::fmt::Debug for PrivateKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrivateKey").field("curve", &self.curve).finish_non_exhaustive()
    }
}

impl PrivateKey {
    /// Imports a big-endian scalar of exactly `field_len` bytes; rejects
    /// `d = 0` and `d >= n`.
    pub(crate) fn from_bytes(curve: Curve, bytes: &[u8]) -> Result<Self, EcError> {
        if bytes.len() != curve.field_len() {
            return Err(EcError::Invalid);
        }
        let ok = with_group!(curve, g => g.scalar_in_range(&from_be(bytes)));
        if ok == 1 {
            Ok(Self { curve, d: bytes.to_vec() })
        } else {
            Err(EcError::Invalid)
        }
    }
    pub(crate) fn curve(&self) -> Curve {
        self.curve
    }
    pub(crate) fn d_bytes(&self) -> &[u8] {
        &self.d
    }
    /// `Q = d * G` (constant time in `d`).
    pub(crate) fn public_key(&self) -> PublicKey {
        let (x, y) = with_group!(self.curve, g => {
            let (x, y) = g.to_affine(&g.mul(&g.generator(), &self.d)).expect("d in [1, n-1]");
            (to_be(&x), to_be(&y))
        });
        PublicKey { curve: self.curve, x, y }
    }
}

/// Validated public key: affine `(x, y)` on the curve (never the identity),
/// each coordinate as `field_len` big-endian bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PublicKey {
    curve: Curve,
    x: Vec<u8>,
    y: Vec<u8>,
}

impl PublicKey {
    /// Imports affine coordinates of exactly `field_len` bytes each (JWK
    /// `x`/`y`); rejects coordinates `>= p` and points off the curve.
    pub(crate) fn from_affine(curve: Curve, x: &[u8], y: &[u8]) -> Result<Self, EcError> {
        let len = curve.field_len();
        if x.len() != len || y.len() != len {
            return Err(EcError::Invalid);
        }
        let ok = with_group!(curve, g => g.point_from_affine(&from_be(x), &from_be(y)).is_some());
        if !ok {
            return Err(EcError::Invalid);
        }
        Ok(Self { curve, x: x.to_vec(), y: y.to_vec() })
    }

    /// Imports a SEC 1 point: uncompressed `04 || x || y` or compressed
    /// `02/03 || x`. The identity (`00`) and hybrid forms are rejected.
    pub(crate) fn from_sec1(curve: Curve, bytes: &[u8]) -> Result<Self, EcError> {
        let len = curve.field_len();
        match bytes.first() {
            Some(0x04) if bytes.len() == 1 + 2 * len => {
                Self::from_affine(curve, &bytes[1..1 + len], &bytes[1 + len..])
            }
            Some(&tag @ (0x02 | 0x03)) if bytes.len() == 1 + len => {
                let x = &bytes[1..];
                let y = with_group!(curve, g => g.decompress(&from_be(x), tag == 0x03).map(|y| to_be(&y)));
                let y = y.ok_or(EcError::Invalid)?;
                Self::from_affine(curve, x, &y)
            }
            _ => Err(EcError::Invalid),
        }
    }

    /// Uncompressed SEC 1 encoding `04 || x || y` (Web Crypto "raw" export).
    pub(crate) fn to_sec1(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + 2 * self.x.len());
        out.push(0x04);
        out.extend_from_slice(&self.x);
        out.extend_from_slice(&self.y);
        out
    }

    /// Compressed SEC 1 encoding `02/03 || x`.
    #[cfg(test)]
    pub(crate) fn to_sec1_compressed(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + self.x.len());
        out.push(0x02 | (self.y[self.y.len() - 1] & 1));
        out.extend_from_slice(&self.x);
        out
    }

    pub(crate) fn curve(&self) -> Curve {
        self.curve
    }
    pub(crate) fn x(&self) -> &[u8] {
        &self.x
    }
    pub(crate) fn y(&self) -> &[u8] {
        &self.y
    }
}

/// Generates a key pair by rejection sampling `d` uniformly from `[1, n-1]`
/// (no modulo bias). `rng` fills its buffer and returns `false` on failure.
pub(crate) fn generate(
    curve: Curve,
    rng: &mut dyn FnMut(&mut [u8]) -> bool,
) -> Result<(PrivateKey, PublicKey), EcError> {
    let mut buf = vec![0u8; curve.field_len()];
    // Rejection probability is below 2^-32 per draw for both curves.
    for _ in 0..64 {
        if !rng(&mut buf) {
            wipe(&mut buf);
            return Err(EcError::Rng);
        }
        let ok = with_group!(curve, g => g.scalar_in_range(&from_be(&buf)));
        if ok == 1 {
            let key = PrivateKey { curve, d: buf };
            let public = key.public_key();
            return Ok((key, public));
        }
    }
    wipe(&mut buf);
    Err(EcError::Rng)
}

/// Replaces a secret buffer, wiping the old contents.
fn replace(new: Vec<u8>, dst: &mut Vec<u8>) {
    wipe(dst);
    *dst = new;
}

/// ECDSA signature over `hash(msg)` with an RFC 6979 deterministic nonce
/// (HMAC_DRBG instantiated with `hash`). Non-empty `extra` is mixed in as
/// the additional data `k'` of RFC 6979 section 3.6. Returns the raw
/// IEEE P1363 encoding `r || s`, each `field_len` bytes.
pub(crate) fn ecdsa_sign(key: &PrivateKey, hash: Hash, msg: &[u8], extra: &[u8]) -> Result<Vec<u8>, EcError> {
    with_group!(key.curve, g => sign_impl(g, &key.d, hash, msg, extra))
}

fn sign_impl<const N: usize>(
    g: &Group<N>,
    d: &[u8],
    hash: Hash,
    msg: &[u8],
    extra: &[u8],
) -> Result<Vec<u8>, EcError> {
    let len = 8 * N;
    let mut h1 = hash.digest(msg);
    let e = g.hash_to_scalar(&h1);
    wipe(&mut h1);
    // bits2octets(h1) = int2octets(bits2int(h1) mod q).
    let mut e_octets = to_be(&e);
    let mut d_limbs = from_be::<N>(d);

    let hlen = hash.output_len();
    let mut v = vec![0x01u8; hlen];
    let mut k = vec![0x00u8; hlen];
    replace(Hmac::new(hash, &k).mac(&[&v, &[0x00], d, &e_octets, extra]), &mut k);
    replace(Hmac::new(hash, &k).mac(&[&v]), &mut v);
    replace(Hmac::new(hash, &k).mac(&[&v, &[0x01], d, &e_octets, extra]), &mut k);
    replace(Hmac::new(hash, &k).mac(&[&v]), &mut v);
    wipe(&mut e_octets);

    let mut result = Err(EcError::Invalid);
    // A retry needs k >= n, r = 0 or s = 0: probability below 2^-32 each.
    for _ in 0..64 {
        let prf = Hmac::new(hash, &k);
        let mut t = Vec::with_capacity(len + hlen);
        while t.len() < len {
            replace(prf.mac(&[&v]), &mut v);
            t.extend_from_slice(&v);
        }
        let mut nonce = bits2int::<N>(&t);
        wipe(&mut t);
        let sig = if g.scalar_in_range(&nonce) == 1 { g.sign_with_k(&nonce, &e, &d_limbs) } else { None };
        wipe_limbs(&mut nonce);
        if let Some(sig) = sig {
            result = Ok(sig);
            break;
        }
        replace(prf.mac(&[&v, &[0x00]]), &mut k);
        replace(Hmac::new(hash, &k).mac(&[&v]), &mut v);
    }
    wipe_limbs(&mut d_limbs);
    wipe(&mut k);
    wipe(&mut v);
    result
}

/// Verifies a raw `r || s` signature over `hash(msg)`. Wrong length or
/// `r`, `s` outside `[1, n-1]` yield `false`.
pub(crate) fn ecdsa_verify(key: &PublicKey, hash: Hash, msg: &[u8], sig: &[u8]) -> bool {
    let h = hash.digest(msg);
    with_group!(key.curve, g => {
        match g.point_from_affine(&from_be(&key.x), &from_be(&key.y)) {
            Some(q) => g.verify(&q, &h, sig),
            None => false,
        }
    })
}

/// ECDH shared secret: the x coordinate of `d * Q`, `field_len` bytes.
pub(crate) fn ecdh(private: &PrivateKey, public: &PublicKey) -> Result<Vec<u8>, EcError> {
    if private.curve != public.curve {
        return Err(EcError::Invalid);
    }
    with_group!(private.curve, g => {
        let q = g.point_from_affine(&from_be(&public.x), &from_be(&public.y)).ok_or(EcError::Invalid)?;
        let (x, _) = g.to_affine(&g.mul(&q, &private.d)).ok_or(EcError::Invalid)?;
        Ok(to_be(&x))
    })
}

#[cfg(test)]
mod tests {
    use super::super::hash::hex;
    use super::*;

    fn p256_key() -> PrivateKey {
        PrivateKey::from_bytes(Curve::P256, &hex("C9AFA9D845BA75166B5C215767B1D6934E50C3DB36E89B127B8A622B120F6721"))
            .unwrap()
    }

    fn p384_key() -> PrivateKey {
        PrivateKey::from_bytes(
            Curve::P384,
            &hex("6B9D3DAD2E1B8C1C05B19875B6659F4DE23C3B667BF297BA9AA47740787137D8
                  96D5724E4C70A825F872C9EA60D2EDF5"),
        )
        .unwrap()
    }

    fn check_rfc6979(key: &PrivateKey, vectors: &[(Hash, &[u8], &str, &str)]) {
        let public = key.public_key();
        for &(hash, msg, r, s) in vectors {
            let mut expected = hex(r);
            expected.extend_from_slice(&hex(s));
            let sig = ecdsa_sign(key, hash, msg, &[]).unwrap();
            assert_eq!(sig, expected, "{hash:?} {:?}", std::str::from_utf8(msg));
            assert!(ecdsa_verify(&public, hash, msg, &sig));
            assert!(!ecdsa_verify(&public, hash, b"tampered", &sig));
            let mut bad = sig.clone();
            bad[5] ^= 1;
            assert!(!ecdsa_verify(&public, hash, msg, &bad));
            let mut bad = sig.clone();
            let last = bad.len() - 1;
            bad[last] ^= 0x80;
            assert!(!ecdsa_verify(&public, hash, msg, &bad));
            assert!(!ecdsa_verify(&public, hash, msg, &sig[1..]));
            // Signing with extra entropy changes the nonce but stays valid.
            let sig2 = ecdsa_sign(key, hash, msg, b"extra entropy").unwrap();
            assert_ne!(sig2, sig);
            assert!(ecdsa_verify(&public, hash, msg, &sig2));
        }
    }

    #[test]
    fn rfc6979_a_2_5_p256() {
        let key = p256_key();
        let public = key.public_key();
        assert_eq!(public.x(), hex("60FED4BA255A9D31C961EB74C6356D68C049B8923B61FA6CE669622E60F29FB6"));
        assert_eq!(public.y(), hex("7903FE1008B8BC99A41AE9E95628BC64F2F1B20C2D7E9F5177A3C294D4462299"));
        check_rfc6979(
            &key,
            &[
                (
                    Hash::Sha1,
                    b"sample",
                    "61340C88C3AAEBEB4F6D667F672CA9759A6CCAA9FA8811313039EE4A35471D32",
                    "6D7F147DAC089441BB2E2FE8F7A3FA264B9C475098FDCF6E00D7C996E1B8B7EB",
                ),
                (
                    Hash::Sha256,
                    b"sample",
                    "EFD48B2AACB6A8FD1140DD9CD45E81D69D2C877B56AAF991C34D0EA84EAF3716",
                    "F7CB1C942D657C41D436C7A1B6E29F65F3E900DBB9AFF4064DC4AB2F843ACDA8",
                ),
                (
                    Hash::Sha384,
                    b"sample",
                    "0EAFEA039B20E9B42309FB1D89E213057CBF973DC0CFC8F129EDDDC800EF7719",
                    "4861F0491E6998B9455193E34E7B0D284DDD7149A74B95B9261F13ABDE940954",
                ),
                (
                    Hash::Sha512,
                    b"sample",
                    "8496A60B5E9B47C825488827E0495B0E3FA109EC4568FD3F8D1097678EB97F00",
                    "2362AB1ADBE2B8ADF9CB9EDAB740EA6049C028114F2460F96554F61FAE3302FE",
                ),
                (
                    Hash::Sha1,
                    b"test",
                    "0CBCC86FD6ABD1D99E703E1EC50069EE5C0B4BA4B9AC60E409E8EC5910D81A89",
                    "01B9D7B73DFAA60D5651EC4591A0136F87653E0FD780C3B1BC872FFDEAE479B1",
                ),
                (
                    Hash::Sha256,
                    b"test",
                    "F1ABB023518351CD71D881567B1EA663ED3EFCF6C5132B354F28D3B0B7D38367",
                    "019F4113742A2B14BD25926B49C649155F267E60D3814B4C0CC84250E46F0083",
                ),
                (
                    Hash::Sha384,
                    b"test",
                    "83910E8B48BB0C74244EBDF7F07A1C5413D61472BD941EF3920E623FBCCEBEB6",
                    "8DDBEC54CF8CD5874883841D712142A56A8D0F218F5003CB0296B6B509619F2C",
                ),
                (
                    Hash::Sha512,
                    b"test",
                    "461D93F31B6540894788FD206C07CFA0CC35F46FA3C91816FFF1040AD1581A04",
                    "39AF9F15DE0DB8D97E72719C74820D304CE5226E32DEDAE67519E840D1194E55",
                ),
            ],
        );
    }

    #[test]
    fn rfc6979_a_2_6_p384() {
        let key = p384_key();
        let public = key.public_key();
        assert_eq!(
            public.x(),
            hex("EC3A4E415B4E19A4568618029F427FA5DA9A8BC4AE92E02E06AAE5286B300C64DEF8F0EA9055866064A254515480BC13")
        );
        assert_eq!(
            public.y(),
            hex("8015D9B72D7D57244EA8EF9AC0C621896708A59367F9DFB9F54CA84B3F1C9DB1288B231C3AE0D4FE7344FD2533264720")
        );
        check_rfc6979(
            &key,
            &[
                (
                    Hash::Sha1,
                    b"sample",
                    "EC748D839243D6FBEF4FC5C4859A7DFFD7F3ABDDF72014540C16D73309834FA37B9BA002899F6FDA3A4A9386790D4EB2",
                    "A3BCFA947BEEF4732BF247AC17F71676CB31A847B9FF0CBC9C9ED4C1A5B3FACF26F49CA031D4857570CCB5CA4424A443",
                ),
                (
                    Hash::Sha256,
                    b"sample",
                    "21B13D1E013C7FA1392D03C5F99AF8B30C570C6F98D4EA8E354B63A21D3DAA33BDE1E888E63355D92FA2B3C36D8FB2CD",
                    "F3AA443FB107745BF4BD77CB3891674632068A10CA67E3D45DB2266FA7D1FEEBEFDC63ECCD1AC42EC0CB8668A4FA0AB0",
                ),
                (
                    Hash::Sha384,
                    b"sample",
                    "94EDBB92A5ECB8AAD4736E56C691916B3F88140666CE9FA73D64C4EA95AD133C81A648152E44ACF96E36DD1E80FABE46",
                    "99EF4AEB15F178CEA1FE40DB2603138F130E740A19624526203B6351D0A3A94FA329C145786E679E7B82C71A38628AC8",
                ),
                (
                    Hash::Sha512,
                    b"sample",
                    "ED0959D5880AB2D869AE7F6C2915C6D60F96507F9CB3E047C0046861DA4A799CFE30F35CC900056D7C99CD7882433709",
                    "512C8CCEEE3890A84058CE1E22DBC2198F42323CE8ACA9135329F03C068E5112DC7CC3EF3446DEFCEB01A45C2667FDD5",
                ),
                (
                    Hash::Sha1,
                    b"test",
                    "4BC35D3A50EF4E30576F58CD96CE6BF638025EE624004A1F7789A8B8E43D0678ACD9D29876DAF46638645F7F404B11C7",
                    "D5A6326C494ED3FF614703878961C0FDE7B2C278F9A65FD8C4B7186201A2991695BA1C84541327E966FA7B50F7382282",
                ),
                (
                    Hash::Sha256,
                    b"test",
                    "6D6DEFAC9AB64DABAFE36C6BF510352A4CC27001263638E5B16D9BB51D451559F918EEDAF2293BE5B475CC8F0188636B",
                    "2D46F3BECBCC523D5F1A1256BF0C9B024D879BA9E838144C8BA6BAEB4B53B47D51AB373F9845C0514EEFB14024787265",
                ),
                (
                    Hash::Sha384,
                    b"test",
                    "8203B63D3C853E8D77227FB377BCF7B7B772E97892A80F36AB775D509D7A5FEB0542A7F0812998DA8F1DD3CA3CF023DB",
                    "DDD0760448D42D8A43AF45AF836FCE4DE8BE06B485E9B61B827C2F13173923E06A739F040649A667BF3B828246BAA5A5",
                ),
                (
                    Hash::Sha512,
                    b"test",
                    "A0D5D090C9980FAF3C2CE57B7AE951D31977DD11C775D314AF55F76C676447D06FB6495CD21B4B6E340FC236584FB277",
                    "976984E59B4C77B0E8E4460DCA3D9F20E07B9BB1F63BEEFAF576F6B2E8B224634A2092CD3792E0159AD9CEE37659C736",
                ),
            ],
        );
    }

    fn scalar(curve: Curve, small: u8) -> Vec<u8> {
        let mut d = vec![0u8; curve.field_len()];
        *d.last_mut().unwrap() = small;
        d
    }

    fn order_minus(curve: Curve, k: u64) -> Vec<u8> {
        with_group!(curve, g => {
            let mut m = g.n.m;
            let mut borrow = k;
            for w in m.iter_mut() {
                (*w, borrow) = sbb(*w, borrow, 0);
            }
            to_be(&m)
        })
    }

    #[test]
    fn generator_multiples() {
        // 2G for both curves (SEC 2 / NIST point-multiplication test data).
        let two = PrivateKey::from_bytes(Curve::P256, &scalar(Curve::P256, 2)).unwrap().public_key();
        assert_eq!(two.x(), hex("7CF27B188D034F7E8A52380304B51AC3C08969E277F21B35A60B48FC47669978"));
        assert_eq!(two.y(), hex("07775510DB8ED040293D9AC69F7430DBBA7DADE63CE982299E04B79D227873D1"));
        let two = PrivateKey::from_bytes(Curve::P384, &scalar(Curve::P384, 2)).unwrap().public_key();
        assert_eq!(
            two.x(),
            hex("08D999057BA3D2D969260045C55B97F089025959A6F434D651D207D19FB96E9E4FE0E86EBE0E64F85B96A9C75295DF61")
        );
        assert_eq!(
            two.y(),
            hex("8E80F1FA5B1B3CEDB7BFE8DFFD6DBA74B275D875BC6CC43E904E505F256AB4255FFD43E94D39E22D61501E700A940E80")
        );
        for curve in [Curve::P256, Curve::P384] {
            let one = PrivateKey::from_bytes(curve, &scalar(curve, 1)).unwrap().public_key();
            // (n-1) G = -G.
            let neg = PrivateKey::from_bytes(curve, &order_minus(curve, 1)).unwrap().public_key();
            assert_eq!(neg.x(), one.x());
            let neg_y = with_group!(curve, g => to_be(&g.p.neg(&from_be(one.y()))));
            assert_eq!(neg.y(), &neg_y[..]);
            // Doubling formula agrees with the complete addition formula.
            with_group!(curve, g => {
                let p = g.mul(&g.generator(), &scalar(curve, 7));
                assert_eq!(g.to_affine(&g.double(&p)), g.to_affine(&g.add(&p, &p)));
                assert!(g.to_affine(&g.double(&g.identity())).is_none());
                assert!(g.to_affine(&g.add(&g.identity(), &g.identity())).is_none());
                // P + (-P) = O, O + P = P.
                let mut minus = p;
                minus.y = g.p.neg(&minus.y);
                assert!(g.to_affine(&g.add(&p, &minus)).is_none());
                assert_eq!(g.to_affine(&g.add(&g.identity(), &p)), g.to_affine(&p));
                // n G = O (scalar wider than the order is not used by the
                // public API, but the ladder handles it).
                assert!(g.to_affine(&g.mul(&g.generator(), &to_be(&g.n.m))).is_none());
                // (n-2) G + 3 G = G.
                let a = g.mul(&g.generator(), &order_minus(curve, 2));
                let b = g.mul(&g.generator(), &scalar(curve, 3));
                assert_eq!(g.to_affine(&g.add(&a, &b)), g.to_affine(&g.generator()));
            });
        }
    }

    #[test]
    fn scalar_edge_cases() {
        for curve in [Curve::P256, Curve::P384] {
            let len = curve.field_len();
            assert_eq!(PrivateKey::from_bytes(curve, &vec![0; len]).unwrap_err(), EcError::Invalid);
            assert!(PrivateKey::from_bytes(curve, &order_minus(curve, 0)).is_err());
            assert!(PrivateKey::from_bytes(curve, &vec![0xff; len]).is_err());
            assert!(PrivateKey::from_bytes(curve, &order_minus(curve, 1)).is_ok());
            assert!(PrivateKey::from_bytes(curve, &scalar(curve, 1)).is_ok());
            assert!(PrivateKey::from_bytes(curve, &scalar(curve, 1)[1..]).is_err());
            assert!(PrivateKey::from_bytes(curve, &[0; 64]).is_err());
        }
    }

    #[test]
    fn invalid_points_rejected() {
        let public = p256_key().public_key();
        let (x, y) = (public.x().to_vec(), public.y().to_vec());
        let mut bad_y = y.clone();
        bad_y[31] ^= 1;
        assert!(PublicKey::from_affine(Curve::P256, &x, &bad_y).is_err());
        assert!(PublicKey::from_affine(Curve::P256, &x, &y[1..]).is_err());
        assert!(PublicKey::from_affine(Curve::P256, &[0; 32], &[0; 32]).is_err());
        // Coordinates >= p are rejected even if congruent to a valid point.
        let p = to_be(&P256.p.m);
        assert!(PublicKey::from_affine(Curve::P256, &p, &y).is_err());
        assert!(PublicKey::from_affine(Curve::P256, &x, &p).is_err());
        // A y + p alias of a valid coordinate is rejected when it fits.
        let y_alias = with_group!(Curve::P256, g => {
            let mut s = from_be::<4>(&y);
            let mut carry = 0;
            for i in 0..4 {
                (s[i], carry) = adc(s[i], g.p.m[i], carry);
            }
            (carry == 0).then(|| to_be(&s))
        });
        if let Some(alias) = y_alias {
            assert!(PublicKey::from_affine(Curve::P256, &x, &alias).is_err());
        }
        assert!(PublicKey::from_affine(Curve::P384, &x, &y).is_err());
        // SEC 1 parsing.
        let sec1 = public.to_sec1();
        assert_eq!(PublicKey::from_sec1(Curve::P256, &sec1).unwrap(), public);
        assert!(PublicKey::from_sec1(Curve::P384, &sec1).is_err());
        assert!(PublicKey::from_sec1(Curve::P256, &sec1[..64]).is_err());
        assert!(PublicKey::from_sec1(Curve::P256, &[0x00]).is_err());
        assert!(PublicKey::from_sec1(Curve::P256, &[]).is_err());
        let mut hybrid = sec1.clone();
        hybrid[0] = 0x06;
        assert!(PublicKey::from_sec1(Curve::P256, &hybrid).is_err());
        let mut off = sec1.clone();
        off[64] ^= 1;
        assert!(PublicKey::from_sec1(Curve::P256, &off).is_err());
        // ECDH and verification refuse cross-curve inputs.
        let other = p384_key();
        assert_eq!(ecdh(&other, &public).unwrap_err(), EcError::Invalid);
    }

    #[test]
    fn compressed_points() {
        for key in [p256_key(), p384_key()] {
            let public = key.public_key();
            let compressed = public.to_sec1_compressed();
            assert_eq!(PublicKey::from_sec1(key.curve(), &compressed).unwrap(), public);
            let mut flipped = compressed.clone();
            flipped[0] ^= 1;
            let other = PublicKey::from_sec1(key.curve(), &flipped).unwrap();
            assert_eq!(other.x(), public.x());
            assert_ne!(other.y(), public.y());
        }
        // x = 0: whether b is a square or not, the result must be a valid
        // point or an error, never a bogus key.
        let mut c = vec![0x02];
        c.extend_from_slice(&[0u8; 32]);
        if let Ok(k) = PublicKey::from_sec1(Curve::P256, &c) {
            assert!(PublicKey::from_affine(Curve::P256, k.x(), k.y()).is_ok());
        }
        // x >= p is rejected.
        let mut c = vec![0x03];
        c.extend_from_slice(&[0xff; 32]);
        assert!(PublicKey::from_sec1(Curve::P256, &c).is_err());
    }

    #[test]
    fn verify_rejects_out_of_range_signatures() {
        let key = p256_key();
        let public = key.public_key();
        let sig = ecdsa_sign(&key, Hash::Sha256, b"sample", &[]).unwrap();
        let n = to_be(&P256.n.m);
        let zero = [0u8; 32];
        for (r, s) in [(&sig[..32], &zero[..]), (&zero[..], &sig[32..]), (&n[..], &sig[32..]), (&sig[..32], &n[..])] {
            let mut bad = r.to_vec();
            bad.extend_from_slice(s);
            assert!(!ecdsa_verify(&public, Hash::Sha256, b"sample", &bad));
        }
        // (r, n - s) is also a valid ECDSA signature; WebCrypto accepts it.
        let s = from_be::<4>(&sig[32..]);
        let neg_s = P256.n.neg(&s);
        let mut malleated = sig[..32].to_vec();
        malleated.extend_from_slice(&to_be(&neg_s));
        assert!(ecdsa_verify(&public, Hash::Sha256, b"sample", &malleated));
        // Wrong hash fails.
        assert!(!ecdsa_verify(&public, Hash::Sha384, b"sample", &sig));
        // Curve metadata.
        assert_eq!(Curve::from_name("P-256"), Some(Curve::P256));
        assert_eq!(Curve::from_name("P-384"), Some(Curve::P384));
        assert_eq!(Curve::from_name("p-256"), None);
        assert_eq!(Curve::from_name("P-521"), None);
        assert_eq!(Curve::P256.name(), "P-256");
        assert_eq!(Curve::P384.name(), "P-384");
        assert_eq!(Curve::P256.field_len(), 32);
        assert_eq!(Curve::P384.field_len(), 48);
        // Edge case: e == 0 (u1 == 0 in verify) and u1*G == -(u2*Q) (sum == O).
        let q = P256.point_from_affine(&from_be(public.x()), &from_be(public.y())).unwrap();
        let d = from_be::<4>(key.d_bytes());
        let k = from_be::<4>(&scalar(Curve::P256, 9));
        let zero_sig = P256.sign_with_k(&k, &[0; 4], &d).unwrap();
        assert!(P256.verify(&q, &[0; 32], &zero_sig));
    }

    struct TestRng(u64);
    impl TestRng {
        fn fill(&mut self, buf: &mut [u8]) -> bool {
            for b in buf.iter_mut() {
                // xorshift64*: deterministic test randomness only.
                self.0 ^= self.0 >> 12;
                self.0 ^= self.0 << 25;
                self.0 ^= self.0 >> 27;
                *b = (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 56) as u8;
            }
            true
        }
    }

    #[test]
    fn random_roundtrip() {
        let mut rng = TestRng(0x1234_5678_9abc_def1);
        for curve in [Curve::P256, Curve::P384] {
            for i in 0..4u8 {
                let (key, public) = generate(curve, &mut |b| rng.fill(b)).unwrap();
                assert_eq!(key.public_key(), public);
                let msg = [i; 77];
                let sig = ecdsa_sign(&key, Hash::Sha256, &msg, &[i]).unwrap();
                assert_eq!(sig.len(), 2 * curve.field_len());
                assert!(ecdsa_verify(&public, Hash::Sha256, &msg, &sig));
                assert!(!ecdsa_verify(&public, Hash::Sha256, &msg[1..], &sig));
                let (key2, public2) = generate(curve, &mut |b| rng.fill(b)).unwrap();
                assert_eq!(ecdh(&key, &public2).unwrap(), ecdh(&key2, &public).unwrap());
            }
        }
        // A failing random source is reported, and an all-ones source (always
        // >= n) is rejected rather than reduced.
        assert_eq!(generate(Curve::P256, &mut |_| false).unwrap_err(), EcError::Rng);
        assert_eq!(
            generate(Curve::P256, &mut |b| {
                b.fill(0xff);
                true
            })
            .unwrap_err(),
            EcError::Rng
        );
    }

    fn check_cdh(curve: Curve, vectors: &[(&str, &str, &str, &str, &str, &str)]) {
        for &(qx, qy, d, ux, uy, z) in vectors {
            let peer = PublicKey::from_affine(curve, &hex(qx), &hex(qy)).unwrap();
            let key = PrivateKey::from_bytes(curve, &hex(d)).unwrap();
            let public = key.public_key();
            assert_eq!(public.x(), hex(ux));
            assert_eq!(public.y(), hex(uy));
            assert_eq!(ecdh(&key, &peer).unwrap(), hex(z));
        }
    }

    /// NIST CAVP KAS ECC CDH primitive test vectors (first five per curve).
    #[test]
    fn nist_cavp_ecc_cdh() {
        check_cdh(Curve::P256, CDH_P256);
        check_cdh(Curve::P384, CDH_P384);
    }
    const CDH_P256: &[(&str, &str, &str, &str, &str, &str)] = &[
        (
            "700c48f77f56584c5cc632ca65640db91b6bacce3a4df6b42ce7cc838833d287",
            "db71e509e3fd9b060ddb20ba5c51dcc5948d46fbf640dfe0441782cab85fa4ac",
            "7d7dc5f71eb29ddaf80d6214632eeae03d9058af1fb6d22ed80badb62bc1a534",
            "ead218590119e8876b29146ff89ca61770c4edbbf97d38ce385ed281d8a6b230",
            "28af61281fd35e2fa7002523acc85a429cb06ee6648325389f59edfce1405141",
            "46fc62106420ff012e54a434fbdd2d25ccc5852060561e68040dd7778997bd7b",
        ),
        (
            "809f04289c64348c01515eb03d5ce7ac1a8cb9498f5caa50197e58d43a86a7ae",
            "b29d84e811197f25eba8f5194092cb6ff440e26d4421011372461f579271cda3",
            "38f65d6dce47676044d58ce5139582d568f64bb16098d179dbab07741dd5caf5",
            "119f2f047902782ab0c9e27a54aff5eb9b964829ca99c06b02ddba95b0a3f6d0",
            "8f52b726664cac366fc98ac7a012b2682cbd962e5acb544671d41b9445704d1d",
            "057d636096cb80b67a8c038c890e887d1adfa4195e9b3ce241c8a778c59cda67",
        ),
        (
            "a2339c12d4a03c33546de533268b4ad667debf458b464d77443636440ee7fec3",
            "ef48a3ab26e20220bcda2c1851076839dae88eae962869a497bf73cb66faf536",
            "1accfaf1b97712b85a6f54b148985a1bdc4c9bec0bd258cad4b3d603f49f32c8",
            "d9f2b79c172845bfdb560bbb01447ca5ecc0470a09513b6126902c6b4f8d1051",
            "f815ef5ec32128d3487834764678702e64e164ff7315185e23aff5facd96d7bc",
            "2d457b78b4614132477618a5b077965ec90730a8c81a1c75d6d4ec68005d67ec",
        ),
        (
            "df3989b9fa55495719b3cf46dccd28b5153f7808191dd518eff0c3cff2b705ed",
            "422294ff46003429d739a33206c8752552c8ba54a270defc06e221e0feaf6ac4",
            "207c43a79bfee03db6f4b944f53d2fb76cc49ef1c9c4d34d51b6c65c4db6932d",
            "24277c33f450462dcb3d4801d57b9ced05188f16c28eda873258048cd1607e0d",
            "c4789753e2b1f63b32ff014ec42cd6a69fac81dfe6d0d6fd4af372ae27c46f88",
            "96441259534b80f6aee3d287a6bb17b5094dd4277d9e294f8fe73e48bf2a0024",
        ),
        (
            "41192d2813e79561e6a1d6f53c8bc1a433a199c835e141b05a74a97b0faeb922",
            "1af98cc45e98a7e041b01cf35f462b7562281351c8ebf3ffa02e33a0722a1328",
            "59137e38152350b195c9718d39673d519838055ad908dd4757152fd8255c09bf",
            "a8c5fdce8b62c5ada598f141adb3b26cf254c280b2857a63d2ad783a73115f6b",
            "806e1aafec4af80a0d786b3de45375b517a7e5b51ffb2c356537c9e6ef227d4a",
            "19d44c8d63e8e8dd12c22a87b8cd4ece27acdde04dbf47f7f27537a6999a8e62",
        ),
    ];
    const CDH_P384: &[(&str, &str, &str, &str, &str, &str)] = &[
        (
            "a7c76b970c3b5fe8b05d2838ae04ab47697b9eaf52e764592efda27fe7513272734466b400091adbf2d68c58e0c50066",
            "ac68f19f2e1cb879aed43a9969b91a0839c4c38a49749b661efedf243451915ed0905a32b060992b468c64766fc8437a",
            "3cc3122a68f0d95027ad38c067916ba0eb8c38894d22e1b15618b6818a661774ad463b205da88cf699ab4d43c9cf98a1",
            "9803807f2f6d2fd966cdd0290bd410c0190352fbec7ff6247de1302df86f25d34fe4a97bef60cff548355c015dbb3e5f",
            "ba26ca69ec2f5b5d9dad20cc9da711383a9dbe34ea3fa5a2af75b46502629ad54dd8b7d73a8abb06a3a3be47d650cc99",
            "5f9d29dc5e31a163060356213669c8ce132e22f57c9a04f40ba7fcead493b457e5621e766c40a2e3d4d6a04b25e533f1",
        ),
        (
            "30f43fcf2b6b00de53f624f1543090681839717d53c7c955d1d69efaf0349b7363acb447240101cbb3af6641ce4b88e0",
            "25e46c0c54f0162a77efcc27b6ea792002ae2ba82714299c860857a68153ab62e525ec0530d81b5aa15897981e858757",
            "92860c21bde06165f8e900c687f8ef0a05d14f290b3f07d8b3a8cc6404366e5d5119cd6d03fb12dc58e89f13df9cd783",
            "ea4018f5a307c379180bf6a62fd2ceceebeeb7d4df063a66fb838aa35243419791f7e2c9d4803c9319aa0eb03c416b66",
            "68835a91484f05ef028284df6436fb88ffebabcdd69ab0133e6735a1bcfb37203d10d340a8328a7b68770ca75878a1a6",
            "a23742a2c267d7425fda94b93f93bbcc24791ac51cd8fd501a238d40812f4cbfc59aac9520d758cf789c76300c69d2ff",
        ),
        (
            "1aefbfa2c6c8c855a1a216774550b79a24cda37607bb1f7cc906650ee4b3816d68f6a9c75da6e4242cebfb6652f65180",
            "419d28b723ebadb7658fcebb9ad9b7adea674f1da3dc6b6397b55da0f61a3eddacb4acdb14441cb214b04a0844c02fa3",
            "12cf6a223a72352543830f3f18530d5cb37f26880a0b294482c8a8ef8afad09aa78b7dc2f2789a78c66af5d1cc553853",
            "fcfcea085e8cf74d0dced1620ba8423694f903a219bbf901b0b59d6ac81baad316a242ba32bde85cb248119b852fab66",
            "972e3c68c7ab402c5836f2a16ed451a33120a7750a6039f3ff15388ee622b7065f7122bf6d51aefbc29b37b03404581b",
            "3d2e640f350805eed1ff43b40a72b2abed0a518bcebe8f2d15b111b6773223da3c3489121db173d414b5bd5ad7153435",
        ),
        (
            "8bc089326ec55b9cf59b34f0eb754d93596ca290fcb3444c83d4de3a5607037ec397683f8cef07eab2fe357eae36c449",
            "d9d16ce8ac85b3f1e94568521aae534e67139e310ec72693526aa2e927b5b322c95a1a033c229cb6770c957cd3148dd7",
            "8dd48063a3a058c334b5cc7a4ce07d02e5ee6d8f1f3c51a1600962cbab462690ae3cd974fb39e40b0e843daa0fd32de1",
            "e38c9846248123c3421861ea4d32669a7b5c3c08376ad28104399494c84ff5efa3894adb2c6cbe8c3c913ef2eec5bd3c",
            "9fa84024a1028796df84021f7b6c9d02f0f4bd1a612a03cbf75a0beea43fef8ae84b48c60172aadf09c1ad016d0bf3ce",
            "6a42cfc392aba0bfd3d17b7ccf062b91fc09bbf3417612d02a90bdde62ae40c54bb2e56e167d6b70db670097eb8db854",
        ),
        (
            "eb952e2d9ac0c20c6cc48fb225c2ad154f53c8750b003fd3b4ed8ed1dc0defac61bcdde02a2bcfee7067d75d342ed2b0",
            "f1828205baece82d1b267d0d7ff2f9c9e15b69a72df47058a97f3891005d1fb38858f5603de840e591dfa4f6e7d489e1",
            "84ece6cc3429309bd5b23e959793ed2b111ec5cb43b6c18085fcaea9efa0685d98a6262ee0d330ee250bc8a67d0e733f",
            "3222063a2997b302ee60ee1961108ff4c7acf1c0ef1d5fb0d164b84bce71c431705cb9aea9a45f5d73806655a058bee3",
            "e61fa9e7fbe7cd43abf99596a3d3a039e99fa9dc93b0bdd9cad81966d17eeaf557068afa7c78466bb5b22032d1100fa6",
            "ce7ba454d4412729a32bb833a2d1fd2ae612d4667c3a900e069214818613447df8c611de66da200db7c375cf913e4405",
        ),
    ];
}
