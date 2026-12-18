//! AES (FIPS 197) with a bitsliced, table-free S-box and the
//! CBC / CTR / GCM / KW modes used by Web Crypto.
//!
//! No step indexes memory with secret data: SubBytes evaluates the
//! Boyar–Peralta circuit on bit planes, MixColumns uses masked `xtime`,
//! and GHASH multiplies with masks instead of lookup tables.
use super::hash::{ct_eq, wipe};

const RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

/// Boyar–Peralta depth-16 S-box circuit on eight bit planes; `q[i]`
/// holds bit `i` of every lane.
fn sbox_planes(q: &mut [u16; 8]) {
    let (x0, x1, x2, x3, x4, x5, x6, x7) = (q[7], q[6], q[5], q[4], q[3], q[2], q[1], q[0]);
    let y14 = x3 ^ x5;
    let y13 = x0 ^ x6;
    let y9 = x0 ^ x3;
    let y8 = x0 ^ x5;
    let t0 = x1 ^ x2;
    let y1 = t0 ^ x7;
    let y4 = y1 ^ x3;
    let y12 = y13 ^ y14;
    let y2 = y1 ^ x0;
    let y5 = y1 ^ x6;
    let y3 = y5 ^ y8;
    let t1 = x4 ^ y12;
    let y15 = t1 ^ x5;
    let y20 = t1 ^ x1;
    let y6 = y15 ^ x7;
    let y10 = y15 ^ t0;
    let y11 = y20 ^ y9;
    let y7 = x7 ^ y11;
    let y17 = y10 ^ y11;
    let y19 = y10 ^ y8;
    let y16 = t0 ^ y11;
    let y21 = y13 ^ y16;
    let y18 = x0 ^ y16;

    let t2 = y12 & y15;
    let t3 = y3 & y6;
    let t4 = t3 ^ t2;
    let t5 = y4 & x7;
    let t6 = t5 ^ t2;
    let t7 = y13 & y16;
    let t8 = y5 & y1;
    let t9 = t8 ^ t7;
    let t10 = y2 & y7;
    let t11 = t10 ^ t7;
    let t12 = y9 & y11;
    let t13 = y14 & y17;
    let t14 = t13 ^ t12;
    let t15 = y8 & y10;
    let t16 = t15 ^ t12;
    let t17 = t4 ^ t14;
    let t18 = t6 ^ t16;
    let t19 = t9 ^ t14;
    let t20 = t11 ^ t16;
    let t21 = t17 ^ y20;
    let t22 = t18 ^ y19;
    let t23 = t19 ^ y21;
    let t24 = t20 ^ y18;

    let t25 = t21 ^ t22;
    let t26 = t21 & t23;
    let t27 = t24 ^ t26;
    let t28 = t25 & t27;
    let t29 = t28 ^ t22;
    let t30 = t23 ^ t24;
    let t31 = t22 ^ t26;
    let t32 = t31 & t30;
    let t33 = t32 ^ t24;
    let t34 = t23 ^ t33;
    let t35 = t27 ^ t33;
    let t36 = t24 & t35;
    let t37 = t36 ^ t34;
    let t38 = t27 ^ t36;
    let t39 = t29 & t38;
    let t40 = t25 ^ t39;

    let t41 = t40 ^ t37;
    let t42 = t29 ^ t33;
    let t43 = t29 ^ t40;
    let t44 = t33 ^ t37;
    let t45 = t42 ^ t41;
    let z0 = t44 & y15;
    let z1 = t37 & y6;
    let z2 = t33 & x7;
    let z3 = t43 & y16;
    let z4 = t40 & y1;
    let z5 = t29 & y7;
    let z6 = t42 & y11;
    let z7 = t45 & y17;
    let z8 = t41 & y10;
    let z9 = t44 & y12;
    let z10 = t37 & y3;
    let z11 = t33 & y4;
    let z12 = t43 & y13;
    let z13 = t40 & y5;
    let z14 = t29 & y2;
    let z15 = t42 & y9;
    let z16 = t45 & y14;
    let z17 = t41 & y8;

    let t46 = z15 ^ z16;
    let t47 = z10 ^ z11;
    let t48 = z5 ^ z13;
    let t49 = z9 ^ z10;
    let t50 = z2 ^ z12;
    let t51 = z2 ^ z5;
    let t52 = z7 ^ z8;
    let t53 = z0 ^ z3;
    let t54 = z6 ^ z7;
    let t55 = z16 ^ z17;
    let t56 = z12 ^ t48;
    let t57 = t50 ^ t53;
    let t58 = z4 ^ t46;
    let t59 = z3 ^ t54;
    let t60 = t46 ^ t57;
    let t61 = z14 ^ t57;
    let t62 = t52 ^ t58;
    let t63 = t49 ^ t58;
    let t64 = z4 ^ t59;
    let t65 = t61 ^ t62;
    let t66 = z1 ^ t63;
    let s0 = t59 ^ t63;
    let s6 = t56 ^ !t62;
    let s7 = t48 ^ !t60;
    let t67 = t64 ^ t65;
    let s3 = t53 ^ t66;
    let s4 = t51 ^ t66;
    let s5 = t47 ^ t65;
    let s1 = t64 ^ !s3;
    let s2 = t55 ^ !t67;
    *q = [s7, s6, s5, s4, s3, s2, s1, s0];
}

/// Inverse affine map of the S-box (`A^-1(y ^ 0x63)`) on bit planes.
fn inv_affine_planes(q: &mut [u16; 8]) {
    let src = *q;
    for (i, out) in q.iter_mut().enumerate() {
        *out = src[(i + 2) % 8] ^ src[(i + 5) % 8] ^ src[(i + 7) % 8];
    }
    q[0] = !q[0];
    q[2] = !q[2];
}

fn to_planes(bytes: &[u8]) -> [u16; 8] {
    let mut q = [0u16; 8];
    for (lane, &b) in bytes.iter().enumerate() {
        for (bit, plane) in q.iter_mut().enumerate() {
            *plane |= (((b >> bit) & 1) as u16) << lane;
        }
    }
    q
}

fn from_planes(q: &[u16; 8], bytes: &mut [u8]) {
    for (lane, b) in bytes.iter_mut().enumerate() {
        let mut v = 0u8;
        for (bit, plane) in q.iter().enumerate() {
            v |= (((plane >> lane) & 1) as u8) << bit;
        }
        *b = v;
    }
}

fn sub_bytes(bytes: &mut [u8]) {
    let mut q = to_planes(bytes);
    sbox_planes(&mut q);
    from_planes(&q, bytes);
}

fn inv_sub_bytes(bytes: &mut [u8]) {
    // InvS(y) = L(S(L(y))) with L(y) = A^-1(y ^ 0x63), since L(S(x)) = x^-1.
    let mut q = to_planes(bytes);
    inv_affine_planes(&mut q);
    sbox_planes(&mut q);
    inv_affine_planes(&mut q);
    from_planes(&q, bytes);
}

#[inline]
fn xtime(b: u8) -> u8 {
    (b << 1) ^ (0x1b & 0u8.wrapping_sub(b >> 7))
}

fn shift_rows(s: &mut [u8; 16]) {
    let t = *s;
    for c in 0..4 {
        for r in 0..4 {
            s[4 * c + r] = t[4 * ((c + r) % 4) + r];
        }
    }
}

fn inv_shift_rows(s: &mut [u8; 16]) {
    let t = *s;
    for c in 0..4 {
        for r in 0..4 {
            s[4 * ((c + r) % 4) + r] = t[4 * c + r];
        }
    }
}

fn mix_columns(s: &mut [u8; 16]) {
    for col in s.chunks_exact_mut(4) {
        let (a0, a1, a2, a3) = (col[0], col[1], col[2], col[3]);
        let all = a0 ^ a1 ^ a2 ^ a3;
        col[0] ^= all ^ xtime(a0 ^ a1);
        col[1] ^= all ^ xtime(a1 ^ a2);
        col[2] ^= all ^ xtime(a2 ^ a3);
        col[3] ^= all ^ xtime(a3 ^ a0);
    }
}

fn inv_mix_columns(s: &mut [u8; 16]) {
    // InvMixColumns = MixColumns ∘ (multiply by {04}x^2 + {05} per column).
    for col in s.chunks_exact_mut(4) {
        let u = xtime(xtime(col[0] ^ col[2]));
        let v = xtime(xtime(col[1] ^ col[3]));
        col[0] ^= u;
        col[1] ^= v;
        col[2] ^= u;
        col[3] ^= v;
    }
    mix_columns(s);
}

fn add_round_key(s: &mut [u8; 16], k: &[u8; 16]) {
    for (a, b) in s.iter_mut().zip(k) {
        *a ^= b;
    }
}

pub(crate) struct Aes {
    keys: [[u8; 16]; 15],
    rounds: usize,
}

impl Drop for Aes {
    fn drop(&mut self) {
        for k in self.keys.iter_mut() {
            wipe(k);
        }
    }
}

impl Aes {
    /// Expands a 128-, 192- or 256-bit key.
    pub(crate) fn new(key: &[u8]) -> Option<Self> {
        let nk = match key.len() {
            16 | 24 | 32 => key.len() / 4,
            _ => return None,
        };
        let rounds = nk + 6;
        let total = 4 * (rounds + 1);
        let mut w = vec![[0u8; 4]; total];
        for (i, word) in key.chunks_exact(4).enumerate() {
            w[i].copy_from_slice(word);
        }
        for i in nk..total {
            let mut t = w[i - 1];
            if i % nk == 0 {
                t.rotate_left(1);
                sub_bytes(&mut t);
                t[0] ^= RCON[i / nk - 1];
            } else if nk > 6 && i % nk == 4 {
                sub_bytes(&mut t);
            }
            for j in 0..4 {
                w[i][j] = w[i - nk][j] ^ t[j];
            }
        }
        let mut keys = [[0u8; 16]; 15];
        for (r, k) in keys.iter_mut().enumerate().take(rounds + 1) {
            for c in 0..4 {
                k[4 * c..4 * c + 4].copy_from_slice(&w[4 * r + c]);
            }
        }
        for word in w.iter_mut() {
            wipe(word);
        }
        Some(Self { keys, rounds })
    }

    pub(crate) fn encrypt_block(&self, s: &mut [u8; 16]) {
        add_round_key(s, &self.keys[0]);
        for r in 1..self.rounds {
            sub_bytes(s);
            shift_rows(s);
            mix_columns(s);
            add_round_key(s, &self.keys[r]);
        }
        sub_bytes(s);
        shift_rows(s);
        add_round_key(s, &self.keys[self.rounds]);
    }

    pub(crate) fn decrypt_block(&self, s: &mut [u8; 16]) {
        add_round_key(s, &self.keys[self.rounds]);
        for r in (1..self.rounds).rev() {
            inv_shift_rows(s);
            inv_sub_bytes(s);
            add_round_key(s, &self.keys[r]);
            inv_mix_columns(s);
        }
        inv_shift_rows(s);
        inv_sub_bytes(s);
        add_round_key(s, &self.keys[0]);
    }
}

/// AES-CBC with PKCS#7 padding (SP 800-38A section 6.2).
pub(crate) fn cbc_encrypt(aes: &Aes, iv: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let pad = 16 - data.len() % 16;
    let mut out = Vec::with_capacity(data.len() + pad);
    out.extend_from_slice(data);
    out.resize(data.len() + pad, pad as u8);
    let mut prev = *iv;
    for chunk in out.chunks_exact_mut(16) {
        let mut block = [0u8; 16];
        for i in 0..16 {
            block[i] = chunk[i] ^ prev[i];
        }
        aes.encrypt_block(&mut block);
        chunk.copy_from_slice(&block);
        prev = block;
    }
    out
}

/// Decrypts AES-CBC and strips PKCS#7 padding. The padding check runs
/// over the whole final block without data-dependent branches.
pub(crate) fn cbc_decrypt(aes: &Aes, iv: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
    if data.is_empty() || data.len() % 16 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(data.len());
    let mut prev = *iv;
    for chunk in data.chunks_exact(16) {
        let mut block = [0u8; 16];
        block.copy_from_slice(chunk);
        aes.decrypt_block(&mut block);
        for i in 0..16 {
            block[i] ^= prev[i];
        }
        out.extend_from_slice(&block);
        prev.copy_from_slice(chunk);
    }
    let last = &out[out.len() - 16..];
    let pad = last[15];
    // bad == 0 iff 1 <= pad <= 16 and the last `pad` bytes all equal `pad`.
    let mut bad = ct_is_zero(pad) | ct_gt(pad, 16);
    for (i, &b) in last.iter().enumerate() {
        let pos = 16 - i as u8; // distance from the end, 16..=1
        let in_pad = !ct_gt(pos, pad); // pos <= pad
        bad |= in_pad & !ct_is_zero(b ^ pad);
    }
    if std::hint::black_box(bad) != 0 {
        wipe(&mut out);
        return None;
    }
    let len = out.len() - pad as usize;
    out.truncate(len);
    Some(out)
}

/// 0xff when `x == 0`, else 0.
#[inline]
fn ct_is_zero(x: u8) -> u8 {
    (((x as u16).wrapping_sub(1) >> 8) as u8) & 0xff
}

/// 0xff when `a > b`, else 0.
#[inline]
fn ct_gt(a: u8, b: u8) -> u8 {
    (((b as u16).wrapping_sub(a as u16) >> 8) & 0xff) as u8
}

/// AES-CTR (SP 800-38A section 6.5). The rightmost `length` bits of the
/// counter block increment modulo 2^length; `None` when the input would
/// reuse a counter value.
pub(crate) fn ctr(aes: &Aes, counter: &[u8; 16], length: u32, data: &[u8]) -> Option<Vec<u8>> {
    if length == 0 || length > 128 {
        return None;
    }
    let blocks = data.len().div_ceil(16) as u128;
    if length < 128 && blocks > (1u128 << length) {
        return None;
    }
    let mask = if length == 128 { u128::MAX } else { (1u128 << length) - 1 };
    let initial = u128::from_be_bytes(*counter);
    let fixed = initial & !mask;
    let mut count = initial & mask;
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks(16) {
        let mut ks = (fixed | count).to_be_bytes();
        aes.encrypt_block(&mut ks);
        out.extend(chunk.iter().zip(ks).map(|(a, b)| a ^ b));
        count = count.wrapping_add(1) & mask;
    }
    Some(out)
}

/// Multiplication in GF(2^128) with the GCM bit order (SP 800-38D 6.3),
/// using masks so the running time is independent of both operands.
fn gf_mul(x: u128, y: u128) -> u128 {
    let mut z = 0u128;
    let mut v = y;
    for i in 0..128 {
        let bit = (x >> (127 - i)) & 1;
        z ^= v & 0u128.wrapping_sub(bit);
        let lsb = v & 1;
        v = (v >> 1) ^ ((0xe1u128 << 120) & 0u128.wrapping_sub(lsb));
    }
    z
}

fn ghash_update(h: u128, y: &mut u128, data: &[u8]) {
    for chunk in data.chunks(16) {
        let mut block = [0u8; 16];
        block[..chunk.len()].copy_from_slice(chunk);
        *y = gf_mul(*y ^ u128::from_be_bytes(block), h);
    }
}

fn gcm_core(aes: &Aes, iv: &[u8], data: &[u8]) -> (Vec<u8>, u128, [u8; 16]) {
    let mut zero = [0u8; 16];
    aes.encrypt_block(&mut zero);
    let h = u128::from_be_bytes(zero);
    let j0 = if iv.len() == 12 {
        let mut b = [0u8; 16];
        b[..12].copy_from_slice(iv);
        b[15] = 1;
        u128::from_be_bytes(b)
    } else {
        let mut y = 0u128;
        ghash_update(h, &mut y, iv);
        let lens = (iv.len() as u128).wrapping_mul(8);
        y = gf_mul(y ^ lens, h);
        y
    };
    let inc32 = |v: u128| (v & !0xffff_ffffu128) | ((v as u32).wrapping_add(1) as u128);
    let mut counter = inc32(j0);
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks(16) {
        let mut ks = counter.to_be_bytes();
        aes.encrypt_block(&mut ks);
        out.extend(chunk.iter().zip(ks).map(|(a, b)| a ^ b));
        counter = inc32(counter);
    }
    let mut tag_mask = j0.to_be_bytes();
    aes.encrypt_block(&mut tag_mask);
    (out, h, tag_mask)
}

fn gcm_tag(h: u128, mask: &[u8; 16], aad: &[u8], ciphertext: &[u8]) -> [u8; 16] {
    let mut y = 0u128;
    ghash_update(h, &mut y, aad);
    ghash_update(h, &mut y, ciphertext);
    let lens = ((aad.len() as u128 * 8) << 64) | (ciphertext.len() as u128 * 8);
    y = gf_mul(y ^ lens, h);
    let mut tag = y.to_be_bytes();
    for (t, m) in tag.iter_mut().zip(mask) {
        *t ^= m;
    }
    tag
}

/// Maximum GCM plaintext: 2^39 - 256 bits (SP 800-38D section 5.2.1.1).
const GCM_MAX: u64 = (1 << 36) - 32;

fn gcm_params_ok(iv: &[u8], data_len: usize, tag_len: usize) -> bool {
    !iv.is_empty()
        && (data_len as u64) <= GCM_MAX
        && matches!(tag_len, 4 | 8 | 12 | 13 | 14 | 15 | 16)
}

/// AES-GCM encryption; returns ciphertext || tag (`tag_len` bytes).
pub(crate) fn gcm_encrypt(aes: &Aes, iv: &[u8], aad: &[u8], data: &[u8], tag_len: usize) -> Option<Vec<u8>> {
    if !gcm_params_ok(iv, data.len(), tag_len) {
        return None;
    }
    let (mut out, h, mask) = gcm_core(aes, iv, data);
    let tag = gcm_tag(h, &mask, aad, &out);
    out.extend_from_slice(&tag[..tag_len]);
    Some(out)
}

/// AES-GCM decryption of ciphertext || tag with constant-time tag check.
pub(crate) fn gcm_decrypt(aes: &Aes, iv: &[u8], aad: &[u8], data: &[u8], tag_len: usize) -> Option<Vec<u8>> {
    if data.len() < tag_len || !gcm_params_ok(iv, data.len() - tag_len, tag_len) {
        return None;
    }
    let (ciphertext, tag) = data.split_at(data.len() - tag_len);
    // Authenticate before releasing plaintext.
    let (mut plain, h, mask) = gcm_core(aes, iv, ciphertext);
    let expected = gcm_tag(h, &mask, aad, ciphertext);
    if !ct_eq(&expected[..tag_len], tag) {
        wipe(&mut plain);
        return None;
    }
    Some(plain)
}

const KW_IV: [u8; 8] = [0xa6; 8];

/// AES Key Wrap (RFC 3394 section 2.2.1).
pub(crate) fn kw_wrap(aes: &Aes, data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 16 || data.len() % 8 != 0 {
        return None;
    }
    let n = data.len() / 8;
    let mut a = KW_IV;
    let mut r: Vec<[u8; 8]> = data.chunks_exact(8).map(|c| c.try_into().unwrap()).collect();
    for j in 0..6 {
        for i in 0..n {
            let mut b = [0u8; 16];
            b[..8].copy_from_slice(&a);
            b[8..].copy_from_slice(&r[i]);
            aes.encrypt_block(&mut b);
            let t = ((n * j + i + 1) as u64).to_be_bytes();
            for k in 0..8 {
                a[k] = b[k] ^ t[k];
            }
            r[i].copy_from_slice(&b[8..]);
        }
    }
    let mut out = a.to_vec();
    for block in &r {
        out.extend_from_slice(block);
    }
    Some(out)
}

/// AES Key Unwrap (RFC 3394 section 2.2.2) with constant-time IV check.
pub(crate) fn kw_unwrap(aes: &Aes, data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 24 || data.len() % 8 != 0 {
        return None;
    }
    let n = data.len() / 8 - 1;
    let mut a: [u8; 8] = data[..8].try_into().unwrap();
    let mut r: Vec<[u8; 8]> = data[8..].chunks_exact(8).map(|c| c.try_into().unwrap()).collect();
    for j in (0..6).rev() {
        for i in (0..n).rev() {
            let t = ((n * j + i + 1) as u64).to_be_bytes();
            let mut b = [0u8; 16];
            for k in 0..8 {
                b[k] = a[k] ^ t[k];
            }
            b[8..].copy_from_slice(&r[i]);
            aes.decrypt_block(&mut b);
            a.copy_from_slice(&b[..8]);
            r[i].copy_from_slice(&b[8..]);
        }
    }
    let mut out: Vec<u8> = r.iter().flatten().copied().collect();
    for block in r.iter_mut() {
        wipe(block);
    }
    if !ct_eq(&a, &KW_IV) {
        wipe(&mut out);
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::super::hash::hex;
    use super::*;

    fn reference_sbox(x: u8) -> u8 {
        let mul = |mut a: u8, mut b: u8| {
            let mut p = 0u8;
            while b != 0 {
                if b & 1 != 0 {
                    p ^= a;
                }
                a = xtime(a);
                b >>= 1;
            }
            p
        };
        let inv = if x == 0 { 0 } else { (1..=255u8).find(|&y| mul(x, y) == 1).unwrap() };
        let mut s = inv;
        for i in 1..5 {
            s ^= inv.rotate_left(i);
        }
        s ^ 0x63
    }

    #[test]
    fn bitsliced_sbox_and_inverse_match_reference_for_all_bytes() {
        for x in 0..=255u8 {
            let mut b = [x];
            sub_bytes(&mut b);
            assert_eq!(b[0], reference_sbox(x), "S({x:#x})");
            inv_sub_bytes(&mut b);
            assert_eq!(b[0], x, "InvS(S({x:#x}))");
        }
    }

    fn block(s: &str) -> [u8; 16] {
        hex(s).try_into().unwrap()
    }

    #[test]
    fn fips197_appendix_c_vectors() {
        let pt = "00112233445566778899aabbccddeeff";
        for (key, ct) in [
            ("000102030405060708090a0b0c0d0e0f", "69c4e0d86a7b0430d8cdb78070b4c55a"),
            ("000102030405060708090a0b0c0d0e0f1011121314151617", "dda97ca4864cdfe06eaf70a0ec0d7191"),
            (
                "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
                "8ea2b7ca516745bfeafc49904b496089",
            ),
        ] {
            let aes = Aes::new(&hex(key)).unwrap();
            let mut b = block(pt);
            aes.encrypt_block(&mut b);
            assert_eq!(b, block(ct));
            aes.decrypt_block(&mut b);
            assert_eq!(b, block(pt));
        }
        assert!(Aes::new(&[0; 20]).is_none());
    }

    #[test]
    fn sp800_38a_cbc_and_ctr_vectors() {
        let aes = Aes::new(&hex("2b7e151628aed2a6abf7158809cf4f3c")).unwrap();
        let pt = hex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51");
        let iv = block("000102030405060708090a0b0c0d0e0f");
        let ct = cbc_encrypt(&aes, &iv, &pt);
        assert_eq!(ct.len(), 48);
        assert_eq!(ct[..32], hex("7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b2")[..]);
        assert_eq!(cbc_decrypt(&aes, &iv, &ct).unwrap(), pt);
        let ctr_block = block("f0f1f2f3f4f5f6f7f8f9fafbfcfdfeff");
        let out = ctr(&aes, &ctr_block, 128, &pt).unwrap();
        assert_eq!(out, hex("874d6191b620e3261bef6864990db6ce9806f66b7970fdff8617187bb9fffdff"));
        assert_eq!(ctr(&aes, &ctr_block, 128, &out).unwrap(), pt);
    }

    #[test]
    fn cbc_rejects_bad_padding_and_lengths() {
        let aes = Aes::new(&[7; 16]).unwrap();
        let iv = [9; 16];
        for len in 0..40 {
            let data: Vec<u8> = (0..len as u8).collect();
            let ct = cbc_encrypt(&aes, &iv, &data);
            assert_eq!(cbc_decrypt(&aes, &iv, &ct).unwrap(), data);
        }
        let mut ct = cbc_encrypt(&aes, &iv, b"exactly sixteen!");
        assert_eq!(ct.len(), 32);
        // Flip the last byte of the first block: the decrypted padding
        // 0x10 turns into 0x11, which is out of range.
        ct[15] ^= 1;
        assert!(cbc_decrypt(&aes, &iv, &ct).is_none());
        assert!(cbc_decrypt(&aes, &iv, &[]).is_none());
        assert!(cbc_decrypt(&aes, &iv, &[0; 15]).is_none());
        // A block whose plaintext ends in 0x00 or 0x11 is invalid padding.
        for last in [0u8, 17, 0x80] {
            let mut p = [last; 16];
            p[0] = 1;
            let mut b = p;
            for i in 0..16 {
                b[i] ^= iv[i];
            }
            aes.encrypt_block(&mut b);
            assert!(cbc_decrypt(&aes, &iv, &b).is_none(), "{last}");
        }
    }

    #[test]
    fn ctr_partial_counter_wraps_and_rejects_reuse() {
        let aes = Aes::new(&[1; 16]).unwrap();
        let mut c = [0u8; 16];
        c[15] = 0xff;
        c[0] = 0xaa;
        // length 8: counter 0xff then wraps to 0x00 without carrying.
        let out = ctr(&aes, &c, 8, &[0; 32]).unwrap();
        let mut k1 = c;
        aes.encrypt_block(&mut k1);
        let mut k2 = c;
        k2[15] = 0;
        aes.encrypt_block(&mut k2);
        assert_eq!(out[..16], k1);
        assert_eq!(out[16..], k2);
        assert!(ctr(&aes, &c, 1, &[0; 33]).is_none());
        assert!(ctr(&aes, &c, 1, &[0; 32]).is_some());
        assert!(ctr(&aes, &c, 0, &[0; 1]).is_none());
    }

    #[test]
    fn gcm_spec_test_vectors() {
        // McGrew–Viega GCM spec, test cases 1, 2, 4, 5, 6, 13, 14.
        let cases = [
            ("00000000000000000000000000000000", "000000000000000000000000", "", "", "", "58e2fccefa7e3061367f1d57a4e7455a"),
            (
                "00000000000000000000000000000000",
                "000000000000000000000000",
                "",
                "00000000000000000000000000000000",
                "0388dace60b6a392f328c2b971b2fe78",
                "ab6e47d42cec13bdf53a67b21257bddf",
            ),
            (
                "feffe9928665731c6d6a8f9467308308",
                "cafebabefacedbaddecaf888",
                "feedfacedeadbeeffeedfacedeadbeefabaddad2",
                "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39",
                "42831ec2217774244b7221b784d0d49ce3aa212f2c02a4e035c17e2329aca12e21d514b25466931c7d8f6a5aac84aa051ba30b396a0aac973d58e091",
                "5bc94fbc3221a5db94fae95ae7121a47",
            ),
            (
                "feffe9928665731c6d6a8f9467308308",
                "cafebabefacedbad",
                "feedfacedeadbeeffeedfacedeadbeefabaddad2",
                "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39",
                "61353b4c2806934a777ff51fa22a4755699b2a714fcdc6f83766e5f97b6c742373806900e49f24b22b097544d4896b424989b5e1ebac0f07c23f4598",
                "3612d2e79e3b0785561be14aaca2fccb",
            ),
            (
                "feffe9928665731c6d6a8f9467308308",
                "9313225df88406e555909c5aff5269aa6a7a9538534f7da1e4c303d2a318a728c3c0c95156809539fcf0e2429a6b525416aedbf5a0de6a57a637b39b",
                "feedfacedeadbeeffeedfacedeadbeefabaddad2",
                "d9313225f88406e5a55909c5aff5269a86a7a9531534f7da2e4c303d8a318a721c3c0c95956809532fcf0e2449a6b525b16aedf5aa0de657ba637b39",
                "8ce24998625615b603a033aca13fb894be9112a5c3a211a8ba262a3cca7e2ca701e4a9a4fba43c90ccdcb281d48c7c6fd62875d2aca417034c34aee5",
                "619cc5aefffe0bfa462af43c1699d050",
            ),
            (
                "0000000000000000000000000000000000000000000000000000000000000000",
                "000000000000000000000000",
                "",
                "",
                "",
                "530f8afbc74536b9a963b4f1c4cb738b",
            ),
            (
                "0000000000000000000000000000000000000000000000000000000000000000",
                "000000000000000000000000",
                "",
                "00000000000000000000000000000000",
                "cea7403d4d606b6e074ec5d3baf39d18",
                "d0d1c8a799996bf0265b98b5d48ab919",
            ),
        ];
        for (key, iv, aad, pt, ct, tag) in cases {
            let aes = Aes::new(&hex(key)).unwrap();
            let (iv, aad, pt) = (hex(iv), hex(aad), hex(pt));
            let mut expected = hex(ct);
            expected.extend(hex(tag));
            let out = gcm_encrypt(&aes, &iv, &aad, &pt, 16).unwrap();
            assert_eq!(out, expected, "key {key}");
            assert_eq!(gcm_decrypt(&aes, &iv, &aad, &out, 16).unwrap(), pt);
            // Truncated tags are prefixes of the full tag.
            let short = gcm_encrypt(&aes, &iv, &aad, &pt, 12).unwrap();
            assert_eq!(short, expected[..expected.len() - 4]);
            assert_eq!(gcm_decrypt(&aes, &iv, &aad, &short, 12).unwrap(), pt);
            // Any flipped bit in ciphertext, tag or AAD fails authentication.
            for i in 0..out.len() {
                let mut bad = out.clone();
                bad[i] ^= 0x01;
                assert!(gcm_decrypt(&aes, &iv, &aad, &bad, 16).is_none());
            }
            let mut bad_aad = aad.clone();
            bad_aad.push(0);
            assert!(gcm_decrypt(&aes, &iv, &bad_aad, &out, 16).is_none());
        }
    }

    #[test]
    fn gcm_rejects_invalid_parameters() {
        let aes = Aes::new(&[0; 16]).unwrap();
        assert!(gcm_encrypt(&aes, &[], &[], b"x", 16).is_none());
        assert!(gcm_encrypt(&aes, &[0; 12], &[], b"x", 11).is_none());
        assert!(gcm_decrypt(&aes, &[0; 12], &[], &[0; 3], 4).is_none());
    }

    #[test]
    fn rfc3394_key_wrap_vectors() {
        let kek = Aes::new(&hex("000102030405060708090a0b0c0d0e0f")).unwrap();
        let key = hex("00112233445566778899aabbccddeeff");
        let wrapped = kw_wrap(&kek, &key).unwrap();
        assert_eq!(wrapped, hex("1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5"));
        assert_eq!(kw_unwrap(&kek, &wrapped).unwrap(), key);
        let kek = Aes::new(&hex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f")).unwrap();
        let key = hex("00112233445566778899aabbccddeeff000102030405060708090a0b0c0d0e0f");
        let wrapped = kw_wrap(&kek, &key).unwrap();
        assert_eq!(
            wrapped,
            hex("28c9f404c4b810f4cbccb35cfb87f8263f5786e2d80ed326cbc7f0e71a99f43bfb988b9b7a02dd21")
        );
        assert_eq!(kw_unwrap(&kek, &wrapped).unwrap(), key);
        let mut bad = wrapped.clone();
        bad[30] ^= 4;
        assert!(kw_unwrap(&kek, &bad).is_none());
        assert!(kw_wrap(&kek, &[0; 12]).is_none());
    }
}
