//! Digests and keyed hash constructions for Web Crypto:
//! SHA-1 (FIPS 180-4), HMAC (RFC 2104), PBKDF2 (RFC 8018) and
//! HKDF (RFC 5869). SHA-2 compression comes from `ferrum_net::digest`.
use ferrum_net::{Sha2, digest::Sha2Hasher};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hash {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
}

impl Hash {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        [Self::Sha1, Self::Sha256, Self::Sha384, Self::Sha512]
            .into_iter()
            .find(|h| name.eq_ignore_ascii_case(h.name()))
    }
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Sha1 => "SHA-1",
            Self::Sha256 => "SHA-256",
            Self::Sha384 => "SHA-384",
            Self::Sha512 => "SHA-512",
        }
    }
    pub(crate) fn output_len(self) -> usize {
        match self {
            Self::Sha1 => 20,
            Self::Sha256 => 32,
            Self::Sha384 => 48,
            Self::Sha512 => 64,
        }
    }
    pub(crate) fn block_len(self) -> usize {
        match self {
            Self::Sha1 | Self::Sha256 => 64,
            Self::Sha384 | Self::Sha512 => 128,
        }
    }
    pub(crate) fn digest(self, data: &[u8]) -> Vec<u8> {
        let mut h = Hasher::new(self);
        h.update(data);
        h.finish()
    }
}

/// Overwrites secret bytes in a way the optimizer may not elide.
pub(crate) fn wipe(bytes: &mut [u8]) {
    for b in bytes.iter_mut() {
        // SAFETY: `b` is a valid, aligned, exclusive reference.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Constant-time equality for MACs and authentication tags. Only the
/// (public) lengths influence control flow.
pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

#[derive(Clone)]
pub(crate) struct Sha1 {
    state: [u32; 5],
    buf: [u8; 64],
    used: usize,
    total: u64,
}

impl Sha1 {
    fn new() -> Self {
        Self {
            state: [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0],
            buf: [0; 64],
            used: 0,
            total: 0,
        }
    }
    fn compress(state: &mut [u32; 5], block: &[u8]) {
        let mut w = [0u32; 80];
        for (dst, word) in w.iter_mut().zip(block.chunks_exact(4)) {
            *dst = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = *state;
        for (i, word) in w.into_iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5a827999),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let v = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            (a, b, c, d, e) = (v, a, b.rotate_left(30), c, d);
        }
        for (slot, v) in state.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(v);
        }
    }
    fn update(&mut self, mut data: &[u8]) {
        self.total = self.total.wrapping_add(data.len() as u64);
        if self.used > 0 {
            let take = (64 - self.used).min(data.len());
            self.buf[self.used..self.used + take].copy_from_slice(&data[..take]);
            self.used += take;
            data = &data[take..];
            if self.used < 64 {
                return;
            }
            Self::compress(&mut self.state, &self.buf);
            self.used = 0;
        }
        let mut parts = data.chunks_exact(64);
        for block in parts.by_ref() {
            Self::compress(&mut self.state, block);
        }
        let rest = parts.remainder();
        self.buf[..rest.len()].copy_from_slice(rest);
        self.used = rest.len();
    }
    fn finish(mut self) -> Vec<u8> {
        let bits = self.total.wrapping_mul(8);
        let mut tail = [0u8; 72];
        tail[0] = 0x80;
        let mut len = 1;
        while (self.used + len) % 64 != 56 {
            len += 1;
        }
        tail[len..len + 8].copy_from_slice(&bits.to_be_bytes());
        self.update(&tail[..len + 8]);
        let out = self.state.iter().flat_map(|w| w.to_be_bytes()).collect();
        self.state = [0; 5];
        wipe(&mut self.buf);
        out
    }
}

#[derive(Clone)]
pub(crate) enum Hasher {
    Sha1(Sha1),
    Sha2(Sha2Hasher),
}

impl Hasher {
    pub(crate) fn new(hash: Hash) -> Self {
        match hash {
            Hash::Sha1 => Self::Sha1(Sha1::new()),
            Hash::Sha256 => Self::Sha2(Sha2Hasher::new(Sha2::Sha256)),
            Hash::Sha384 => Self::Sha2(Sha2Hasher::new(Sha2::Sha384)),
            Hash::Sha512 => Self::Sha2(Sha2Hasher::new(Sha2::Sha512)),
        }
    }
    pub(crate) fn update(&mut self, data: &[u8]) {
        match self {
            Self::Sha1(h) => h.update(data),
            Self::Sha2(h) => h.update(data),
        }
    }
    pub(crate) fn finish(self) -> Vec<u8> {
        match self {
            Self::Sha1(h) => h.finish(),
            Self::Sha2(h) => h.finish(),
        }
    }
}

/// HMAC with precomputed inner and outer states (RFC 2104).
#[derive(Clone)]
pub(crate) struct Hmac {
    inner: Hasher,
    outer: Hasher,
}

impl Hmac {
    pub(crate) fn new(hash: Hash, key: &[u8]) -> Self {
        let block = hash.block_len();
        let mut k = vec![0u8; block];
        if key.len() > block {
            let mut d = hash.digest(key);
            k[..d.len()].copy_from_slice(&d);
            wipe(&mut d);
        } else {
            k[..key.len()].copy_from_slice(key);
        }
        let mut inner = Hasher::new(hash);
        let mut outer = Hasher::new(hash);
        let mut pad: Vec<u8> = k.iter().map(|b| b ^ 0x36).collect();
        inner.update(&pad);
        for (p, b) in pad.iter_mut().zip(&k) {
            *p = b ^ 0x5c;
        }
        outer.update(&pad);
        wipe(&mut pad);
        wipe(&mut k);
        Self { inner, outer }
    }
    pub(crate) fn mac(&self, parts: &[&[u8]]) -> Vec<u8> {
        let mut inner = self.inner.clone();
        for p in parts {
            inner.update(p);
        }
        let mut digest = inner.finish();
        let mut outer = self.outer.clone();
        outer.update(&digest);
        wipe(&mut digest);
        outer.finish()
    }
}

pub(crate) fn hmac(hash: Hash, key: &[u8], data: &[u8]) -> Vec<u8> {
    Hmac::new(hash, key).mac(&[data])
}

/// PBKDF2-HMAC (RFC 8018 section 5.2) with cooperative cancellation checks.
/// Returns `None` if `cancelled()` becomes true; all intermediate buffers are
/// wiped on both completion and cancellation. Callers validate `iterations > 0`.
pub(crate) fn pbkdf2_cancellable(
    hash: Hash,
    password: &[u8],
    salt: &[u8],
    iterations: u32,
    len: usize,
    cancelled: impl Fn() -> bool,
) -> Option<Vec<u8>> {
    if cancelled() {
        return None;
    }
    let prf = Hmac::new(hash, password);
    let mut out = Vec::with_capacity(len);
    let mut block = 1u32;
    while out.len() < len {
        if cancelled() {
            wipe(&mut out);
            return None;
        }
        let mut u = prf.mac(&[salt, &block.to_be_bytes()]);
        let mut t = u.clone();
        for iter in 1..iterations {
            if (iter & 0xff) == 0 && cancelled() {
                wipe(&mut u);
                wipe(&mut t);
                wipe(&mut out);
                return None;
            }
            let next = prf.mac(&[&u]);
            wipe(&mut u);
            u = next;
            for (a, b) in t.iter_mut().zip(&u) {
                *a ^= b;
            }
        }
        let take = (len - out.len()).min(t.len());
        out.extend_from_slice(&t[..take]);
        wipe(&mut u);
        wipe(&mut t);
        block = block.wrapping_add(1);
    }
    Some(out)
}

#[cfg(test)]
pub(crate) fn pbkdf2(hash: Hash, password: &[u8], salt: &[u8], iterations: u32, len: usize) -> Vec<u8> {
    pbkdf2_cancellable(hash, password, salt, iterations, len, || false).unwrap()
}

/// HKDF extract-and-expand (RFC 5869). Returns `None` when `len`
/// exceeds 255 hash blocks.
pub(crate) fn hkdf(hash: Hash, ikm: &[u8], salt: &[u8], info: &[u8], len: usize) -> Option<Vec<u8>> {
    let size = hash.output_len();
    if len > 255 * size {
        return None;
    }
    let zero_salt = vec![0u8; size];
    let mut prk = hmac(hash, if salt.is_empty() { &zero_salt } else { salt }, ikm);
    let expand = Hmac::new(hash, &prk);
    wipe(&mut prk);
    let mut out = Vec::with_capacity(len);
    let mut t: Vec<u8> = Vec::new();
    let mut counter = 1u8;
    while out.len() < len {
        let next = expand.mac(&[&t, info, &[counter]]);
        wipe(&mut t);
        t = next;
        let take = (len - out.len()).min(size);
        out.extend_from_slice(&t[..take]);
        counter = counter.wrapping_add(1);
    }
    wipe(&mut t);
    Some(out)
}

#[cfg(test)]
pub(crate) fn hex(s: &str) -> Vec<u8> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_fips_180_vectors() {
        assert_eq!(Hash::Sha1.digest(b"abc"), hex("a9993e364706816aba3e25717850c26c9cd0d89d"));
        assert_eq!(Hash::Sha1.digest(b""), hex("da39a3ee5e6b4b0d3255bfef95601890afd80709"));
        assert_eq!(
            Hash::Sha1.digest(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            hex("84983e441c3bd26ebaae4aa1f95129e5e54670f1")
        );
        assert_eq!(
            Hash::Sha1.digest(&vec![b'a'; 1_000_000]),
            hex("34aa973cd4c4daa4f61eeb2bdbad27316534016f")
        );
        let mut h = Hasher::new(Hash::Sha1);
        for chunk in b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq".chunks(7) {
            h.update(chunk);
        }
        assert_eq!(h.finish(), hex("84983e441c3bd26ebaae4aa1f95129e5e54670f1"));
    }

    #[test]
    fn hmac_rfc4231_and_rfc2202_vectors() {
        let key = [0x0bu8; 20];
        assert_eq!(
            hmac(Hash::Sha256, &key, b"Hi There"),
            hex("b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7")
        );
        assert_eq!(
            hmac(Hash::Sha384, &key, b"Hi There"),
            hex("afd03944d84895626b0825f4ab46907f15f9dadbe4101ec682aa034c7cebc59cfaea9ea9076ede7f4af152e8b2fa9cb6")
        );
        assert_eq!(
            hmac(Hash::Sha512, &key, b"Hi There"),
            hex("87aa7cdea5ef619d4ff0b4241a1d6cb02379f4e2ce4ec2787ad0b30545e17cdedaa833b7d6b8a702038b274eaea3f4e4be9d914eeb61f1702e696c203a126854")
        );
        assert_eq!(
            hmac(Hash::Sha256, b"Jefe", b"what do ya want for nothing?"),
            hex("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843")
        );
        // RFC 4231 test case 6: key longer than the block size.
        assert_eq!(
            hmac(Hash::Sha256, &[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First"),
            hex("60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54")
        );
        assert_eq!(
            hmac(Hash::Sha1, &key, b"Hi There"),
            hex("b617318655057264e28bc0b6fb378c8ef146be00")
        );
    }

    #[test]
    fn pbkdf2_rfc6070_and_sha256_vectors() {
        assert_eq!(
            pbkdf2(Hash::Sha1, b"password", b"salt", 1, 20),
            hex("0c60c80f961f0e71f3a9b524af6012062fe037a6")
        );
        assert_eq!(
            pbkdf2(Hash::Sha1, b"password", b"salt", 4096, 20),
            hex("4b007901b765489abead49d926f721d065a429c1")
        );
        assert_eq!(
            pbkdf2(Hash::Sha1, b"passwordPASSWORDpassword", b"saltSALTsaltSALTsaltSALTsaltSALTsalt", 4096, 25),
            hex("3d2eec4fe41c849b80c8d83662c0e44a8b291a964cf2f07038")
        );
        assert_eq!(
            pbkdf2(Hash::Sha1, b"pass\0word", b"sa\0lt", 4096, 16),
            hex("56fa6aa75548099dcc37d7f03425e0c3")
        );
        assert_eq!(
            pbkdf2(Hash::Sha256, b"password", b"salt", 1, 32),
            hex("120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b")
        );
        assert_eq!(
            pbkdf2(Hash::Sha256, b"password", b"salt", 4096, 32),
            hex("c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a")
        );
    }

    #[test]
    fn hkdf_rfc5869_vectors() {
        // Test case 1.
        assert_eq!(
            hkdf(
                Hash::Sha256,
                &[0x0b; 22],
                &hex("000102030405060708090a0b0c"),
                &hex("f0f1f2f3f4f5f6f7f8f9"),
                42
            )
            .unwrap(),
            hex("3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865")
        );
        // Test case 3: empty salt and info.
        assert_eq!(
            hkdf(Hash::Sha256, &[0x0b; 22], &[], &[], 42).unwrap(),
            hex("8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8")
        );
        // Test case 4 (SHA-1).
        assert_eq!(
            hkdf(
                Hash::Sha1,
                &[0x0b; 11],
                &hex("000102030405060708090a0b0c"),
                &hex("f0f1f2f3f4f5f6f7f8f9"),
                42
            )
            .unwrap(),
            hex("085a01ea1b10f36933068b56efa5ad81a4f14b822f5b091568a9cdd4f155fda2c22e422478d305f3f896")
        );
        assert!(hkdf(Hash::Sha256, b"k", b"", b"", 255 * 32 + 1).is_none());
    }

    #[test]
    fn constant_time_compare() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }
}
