//! Pure-Rust RFC 8032 Ed25519 signature verification (`APP-14`).
//!
//! Uses TweetNaCl-style 16×16-bit limbs (`[i64; 16]`) over `GF(2^255 - 19)` and
//! reuses `ferrum_net::Sha2::Sha512`. Rejects non-canonical `S >= L`, non-canonical
//! point encodings `y >= p`, identity/invalid points, and mismatched signatures.

use ferrum_net::Sha2;

type Gf = [i64; 16];

const GF0: Gf = [0; 16];
const GF1: Gf = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const D: Gf = [
    30883, 4953, 19914, 30187, 55467, 16705, 2637, 112, 59544, 30585, 16505, 36039, 65139, 11119,
    27886, 20995,
];
const D2: Gf = [
    61785, 9906, 39828, 60374, 45398, 33411, 5274, 224, 53552, 61171, 33010, 6542, 64743, 22239,
    55772, 9222,
];
const I: Gf = [
    41136, 18958, 6951, 50414, 58488, 44335, 6150, 12099, 55207, 15867, 153, 11085, 57099, 20417,
    9344, 11139,
];
const BX: Gf = [
    54554, 36645, 11616, 51542, 42930, 38181, 51040, 26924, 56412, 64982, 57905, 49316, 21502,
    52590, 14035, 8553,
];
const BY: Gf = [
    26200, 26214, 26214, 26214, 26214, 26214, 26214, 26214, 26214, 26214, 26214, 26214, 26214,
    26214, 26214, 26214,
];
const L: [u8; 32] = [
    237, 211, 245, 92, 26, 99, 18, 88, 214, 156, 247, 162, 222, 249, 222, 20, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 16,
];

fn car25519(o: &mut Gf) {
    for i in 0..16 {
        o[i] += 1 << 16;
        let c = o[i] >> 16;
        if i < 15 {
            o[i + 1] += c - 1;
        } else {
            o[0] += 38 * (c - 1);
        }
        o[i] -= c << 16;
    }
}

fn sel25519(p: &mut Gf, q: &mut Gf, b: i64) {
    let c = !(b - 1);
    for i in 0..16 {
        let t = c & (p[i] ^ q[i]);
        p[i] ^= t;
        q[i] ^= t;
    }
}

fn pack25519(o: &mut [u8; 32], n: &Gf) {
    let mut t = *n;
    let mut m = GF0;
    car25519(&mut t);
    car25519(&mut t);
    car25519(&mut t);
    for _ in 0..2 {
        m[0] = t[0] - 0xffed;
        for i in 1..15 {
            m[i] = t[i] - 0xffff - ((m[i - 1] >> 16) & 1);
            m[i - 1] &= 0xffff;
        }
        m[15] = t[15] - 0x7fff - ((m[14] >> 16) & 1);
        let b = (m[15] >> 16) & 1;
        m[14] &= 0xffff;
        sel25519(&mut t, &mut m, 1 - b);
    }
    for i in 0..16 {
        o[2 * i] = (t[i] & 0xff) as u8;
        o[2 * i + 1] = ((t[i] >> 8) & 0xff) as u8;
    }
}

fn unpack25519(n: &[u8; 32]) -> Gf {
    let mut o = GF0;
    for i in 0..16 {
        o[i] = (n[2 * i] as i64) + ((n[2 * i + 1] as i64) << 8);
    }
    o[15] &= 0x7fff;
    o
}

fn add(a: &Gf, b: &Gf) -> Gf {
    let mut o = GF0;
    for i in 0..16 {
        o[i] = a[i] + b[i];
    }
    o
}

fn sub(a: &Gf, b: &Gf) -> Gf {
    let mut o = GF0;
    for i in 0..16 {
        o[i] = a[i] - b[i];
    }
    o
}

fn mul(a: &Gf, b: &Gf) -> Gf {
    let mut t = [0i64; 31];
    for i in 0..16 {
        for j in 0..16 {
            t[i + j] += a[i] * b[j];
        }
    }
    for i in 0..15 {
        t[i] += 38 * t[i + 16];
    }
    let mut o = GF0;
    o.copy_from_slice(&t[..16]);
    car25519(&mut o);
    car25519(&mut o);
    o
}

fn sq(a: &Gf) -> Gf {
    mul(a, a)
}

fn inv25519(i: &Gf) -> Gf {
    let mut c = *i;
    for a in (0..=253).rev() {
        c = sq(&c);
        if a != 2 && a != 4 {
            c = mul(&c, i);
        }
    }
    c
}

fn pow2523(i: &Gf) -> Gf {
    let mut c = *i;
    for a in (0..=250).rev() {
        c = sq(&c);
        if a != 1 {
            c = mul(&c, i);
        }
    }
    c
}

fn neq25519(a: &Gf, b: &Gf) -> bool {
    let mut c = [0u8; 32];
    let mut d = [0u8; 32];
    pack25519(&mut c, a);
    pack25519(&mut d, b);
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= c[i] ^ d[i];
    }
    diff != 0
}

fn par25519(a: &Gf) -> u8 {
    let mut d = [0u8; 32];
    pack25519(&mut d, a);
    d[0] & 1
}

type Pt = [Gf; 4];

fn cswap(p: &mut Pt, q: &mut Pt, b: i64) {
    for i in 0..4 {
        sel25519(&mut p[i], &mut q[i], b);
    }
}

fn add_pt(p: &mut Pt, q: &Pt) {
    let a = mul(&sub(&p[1], &p[0]), &sub(&q[1], &q[0]));
    let b = mul(&add(&p[1], &p[0]), &add(&q[1], &q[0]));
    let c = mul(&mul(&p[3], &q[3]), &D2);
    let d = mul(&add(&p[2], &p[2]), &q[2]);
    let e = sub(&b, &a);
    let f = sub(&d, &c);
    let g = add(&d, &c);
    let h = add(&b, &a);
    p[0] = mul(&e, &f);
    p[1] = mul(&g, &h);
    p[2] = mul(&f, &g);
    p[3] = mul(&e, &h);
}

fn scalarmult(q: &Pt, s: &[u8; 32]) -> Pt {
    let mut p = [GF0, GF1, GF1, GF0];
    let mut q_cur = *q;
    for i in (0..=255).rev() {
        let b = ((s[i >> 3] >> (i & 7)) & 1) as i64;
        cswap(&mut p, &mut q_cur, b);
        add_pt(&mut q_cur, &p);
        let p_copy = p;
        add_pt(&mut p, &p_copy);
        cswap(&mut p, &mut q_cur, b);
    }
    p
}

fn scalarbase(s: &[u8; 32]) -> Pt {
    let q = [BX, BY, GF1, mul(&BX, &BY)];
    scalarmult(&q, s)
}

fn pack_point(r: &mut [u8; 32], p: &Pt) {
    let zi = inv25519(&p[2]);
    let tx = mul(&p[0], &zi);
    let ty = mul(&p[1], &zi);
    pack25519(r, &ty);
    r[31] ^= par25519(&tx) << 7;
}

fn unpackneg(s: &[u8; 32]) -> Option<Pt> {
    // Reject non-canonical y >= p (2^255 - 19).
    let mut canon = [0u8; 32];
    let y = unpack25519(s);
    pack25519(&mut canon, &y);
    for i in 0..31 {
        if canon[i] != s[i] {
            return None;
        }
    }
    if (canon[31] & 0x7f) != (s[31] & 0x7f) {
        return None;
    }

    let num = sub(&sq(&y), &GF1);
    let den = add(&mul(&sq(&y), &D), &GF1);
    let den2 = sq(&den);
    let den4 = sq(&den2);
    let den6 = mul(&den4, &den2);
    let den7 = mul(&den6, &den);
    let mut x = mul(&mul(&num, &den), &mul(&den2, &GF1));
    x = mul(&x, &pow2523(&mul(&num, &den7)));
    let chk = mul(&sq(&x), &den);
    if neq25519(&chk, &num) {
        x = mul(&x, &I);
    }
    let chk2 = mul(&sq(&x), &den);
    if neq25519(&chk2, &num) {
        return None;
    }
    if par25519(&x) == (s[31] >> 7) {
        x = sub(&GF0, &x);
    }
    let t = mul(&x, &y);
    Some([x, y, GF1, t])
}

fn mod_l(r: &mut [u8; 32], x: &mut [i64; 64]) {
    for i in (32..64).rev() {
        let mut carry: i64 = 0;
        let mut j = i - 32;
        while j < i - 12 {
            x[j] += carry - 16 * x[i] * (L[j - (i - 32)] as i64);
            carry = (x[j] + 128) >> 8;
            x[j] -= carry << 8;
            j += 1;
        }
        x[j] += carry;
        x[i] = 0;
    }
    let mut carry: i64 = 0;
    for j in 0..32 {
        x[j] += carry - (x[31] >> 4) * (L[j] as i64);
        carry = x[j] >> 8;
        x[j] &= 255;
    }
    for j in 0..32 {
        x[j] -= carry * (L[j] as i64);
    }
    for i in 0..32 {
        x[i + 1] += x[i] >> 8;
        r[i] = (x[i] & 255) as u8;
    }
}

fn reduce(r: &[u8; 64]) -> [u8; 32] {
    let mut x = [0i64; 64];
    for i in 0..64 {
        x[i] = r[i] as i64;
    }
    let mut out = [0u8; 32];
    mod_l(&mut out, &mut x);
    out
}

fn is_canonical_scalar(s: &[u8; 32]) -> bool {
    for i in (0..32).rev() {
        if s[i] < L[i] {
            return true;
        }
        if s[i] > L[i] {
            return false;
        }
    }
    false
}

/// Verifies an RFC 8032 Ed25519 signature (`sig.len() == 64`) over `msg`
/// using a 32-byte compressed Ed25519 public key (`pk.len() == 32`).
pub fn ed25519_verify(pk: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    if pk.len() != 32 || sig.len() != 64 {
        return false;
    }
    let mut pk_arr = [0u8; 32];
    pk_arr.copy_from_slice(pk);
    let mut r_bytes = [0u8; 32];
    r_bytes.copy_from_slice(&sig[..32]);
    let mut s_bytes = [0u8; 32];
    s_bytes.copy_from_slice(&sig[32..]);

    if !is_canonical_scalar(&s_bytes) {
        return false;
    }
    let Some(q) = unpackneg(&pk_arr) else {
        return false;
    };

    let mut hash_in = Vec::with_capacity(64 + msg.len());
    hash_in.extend_from_slice(&r_bytes);
    hash_in.extend_from_slice(&pk_arr);
    hash_in.extend_from_slice(msg);
    let digest = Sha2::Sha512.hash(&hash_in);
    let mut h64 = [0u8; 64];
    h64.copy_from_slice(&digest);
    let h = reduce(&h64);

    let mut p = scalarmult(&q, &h);
    let sb = scalarbase(&s_bytes);
    add_pt(&mut p, &sb);

    let mut t = [0u8; 32];
    pack_point(&mut t, &p);

    let mut diff = 0u8;
    for i in 0..32 {
        diff |= t[i] ^ r_bytes[i];
    }
    diff == 0
}
