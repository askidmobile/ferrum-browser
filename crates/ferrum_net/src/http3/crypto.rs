//! RFC 9001 sections 5 and 6. Initial keys are derived per destination
//! connection ID. Handshake and 1-RTT keys come from this connection's
//! TLS provider. Each space maintains independent packet numbers.
use crate::Sha2;
use ferrum_platform::quic_crypto::{AesKey, TrafficSecret, wipe};
use std::io::{self, Result};

fn hmac(hash: Sha2, key: &[u8], input: &[u8]) -> Vec<u8> {
    let block = if hash == Sha2::Sha256 { 64 } else { 128 };
    let mut inner = vec![0x36; block];
    let mut outer = vec![0x5c; block];
    let mut k = if key.len() > block {
        hash.hash(key)
    } else {
        key.to_vec()
    };
    for (i, b) in k.iter().enumerate() {
        inner[i] ^= b;
        outer[i] ^= b;
    }
    wipe(&mut k);
    inner.extend_from_slice(input);
    let mut t = hash.hash(&inner);
    outer.extend_from_slice(&t);
    let result = hash.hash(&outer);
    wipe(&mut inner);
    wipe(&mut outer);
    wipe(&mut t);
    result
}

// Empty transcript context. All QUIC labels fit in the first HKDF block.
fn expand(hash: Sha2, secret: &[u8], label: &str, len: usize) -> Vec<u8> {
    assert!(len <= hash.size() && label.len() <= 249);
    let mut info = vec![0, len as u8, (6 + label.len()) as u8];
    info.extend_from_slice(b"tls13 ");
    info.extend_from_slice(label.as_bytes());
    info.extend_from_slice(&[0, 1]);
    let mut result = hmac(hash, secret, &info);
    wipe(&mut result[len..]);
    result.truncate(len);
    result
}

// The header protection key stays fixed across key updates. Derive
// the next 1-RTT key in advance, never in response to an invalid tag.
struct Payload {
    key: AesKey,
    iv: [u8; 12],
}
impl Payload {
    fn new(hash: Sha2, secret: &[u8], key_len: usize) -> Result<Self> {
        let mut key = expand(hash, secret, "quic key", key_len);
        let payload = AesKey::gcm(&key);
        wipe(&mut key);
        let mut iv = expand(hash, secret, "quic iv", 12);
        let nonce = iv.as_slice().try_into().unwrap();
        wipe(&mut iv);
        Ok(Self {
            key: payload?,
            iv: nonce,
        })
    }
    fn nonce(&self, pn: u64) -> [u8; 12] {
        let mut result = self.iv;
        for (b, x) in result[4..].iter_mut().zip(pn.to_be_bytes()) {
            *b ^= x;
        }
        result
    }
}
impl Drop for Payload {
    fn drop(&mut self) {
        wipe(&mut self.iv);
    }
}
struct Secret(Vec<u8>);
impl Drop for Secret {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}
struct Next {
    hash: Sha2,
    len: usize,
    secret: Secret,
    ready: Payload,
}
impl Next {
    fn new(hash: Sha2, len: usize, previous: &[u8]) -> Result<Self> {
        let secret = Secret(expand(hash, previous, "quic ku", hash.size()));
        let ready = Payload::new(hash, &secret.0, len)?;
        Ok(Self {
            hash,
            len,
            secret,
            ready,
        })
    }
}
pub(super) struct Keys {
    payload: Payload,
    mask: AesKey,
    next: Option<Next>,
    previous: Option<(Payload, std::time::Instant)>,
    phase: bool,
    first: u64,
}
impl Keys {
    fn new(hash: Sha2, secret: &[u8], key_len: usize) -> Result<Self> {
        let mut hp = expand(hash, secret, "quic hp", key_len);
        let mask = AesKey::header(&hp);
        wipe(&mut hp);
        Ok(Self {
            payload: Payload::new(hash, secret, key_len)?,
            mask: mask?,
            next: None,
            previous: None,
            phase: false,
            first: 0,
        })
    }
    pub fn from_secret(s: &TrafficSecret) -> Result<Self> {
        let hash = match s.as_bytes().len() {
            32 => Sha2::Sha256,
            48 => Sha2::Sha384,
            _ => return Err(io::Error::other("Unknown QUIC hash")),
        };
        let mut keys = Self::new(hash, s.as_bytes(), s.key_len)?;
        if s.application {
            keys.next = Some(Next::new(hash, s.key_len, s.as_bytes())?);
        }
        Ok(keys)
    }
    pub fn advance(&mut self, first: u64, keep_until: Option<std::time::Instant>) -> Result<()> {
        let n = self
            .next
            .as_mut()
            .ok_or_else(|| io::Error::other("No 1-RTT traffic secret"))?;
        let following = Next::new(n.hash, n.len, &n.secret.0)?;
        let new = std::mem::replace(n, following);
        let old = std::mem::replace(&mut self.payload, new.ready);
        self.previous = keep_until.map(|until| (old, until));
        self.phase = !self.phase;
        self.first = first;
        Ok(())
    }
    pub fn expire(&mut self, now: std::time::Instant) {
        if self.previous.as_ref().is_some_and(|(_, end)| *end <= now) {
            self.previous = None;
        }
    }
    fn header_mask(&self, packet: &[u8], offset: usize) -> Result<[u8; 16]> {
        let sample = packet
            .get(offset..)
            .and_then(|s| s.get(4..20))
            .ok_or_else(|| io::Error::other("Short QUIC header protection sample"))?;
        self.mask.mask(sample.try_into().unwrap())
    }
    pub fn protect(&self, mut header: Vec<u8>, pn: u64, plain: &[u8]) -> Result<Vec<u8>> {
        if self.phase {
            header[0] |= 4;
        }
        let offset = header.len();
        let n = 1 + (header[0] & 3) as usize;
        header.extend_from_slice(&pn.to_be_bytes()[8 - n..]);
        let ciphertext = self
            .payload
            .key
            .seal(&self.payload.nonce(pn), &header, plain)?;
        header.extend_from_slice(&ciphertext);
        let mask = self.header_mask(&header, offset)?;
        header[0] ^= mask[0] & if header[0] & 128 != 0 { 15 } else { 31 };
        for i in 0..n {
            header[offset + i] ^= mask[i + 1];
        }
        Ok(header)
    }
    pub fn unprotect(
        &self,
        packet: &[u8],
        offset: usize,
        expected: u64,
    ) -> Result<(u64, Vec<u8>, bool)> {
        let mask = self.header_mask(packet, offset)?;
        let long = packet[0] & 128 != 0;
        let first = packet[0] ^ (mask[0] & if long { 15 } else { 31 });
        let n = 1 + (first & 3) as usize;
        let mut header = packet[..offset + n].to_vec();
        header[0] = first;
        let mut truncated = 0u64;
        for i in 0..n {
            header[offset + i] ^= mask[1 + i];
            truncated = (truncated << 8) | header[offset + i] as u64;
        }
        let pn = recover(expected, truncated, n);
        if pn >= 1 << 62 {
            return Err(io::Error::other("QUIC packet number limit"));
        }
        let changed = !long && (first & 4 != 0) != self.phase;
        let previous = changed && pn < self.first;
        let key = if previous {
            self.previous.as_ref().map(|(p, _)| p)
        } else if changed {
            self.next.as_ref().map(|n| &n.ready)
        } else {
            Some(&self.payload)
        };
        let payload = key.unwrap_or(&self.payload);
        let data = payload
            .key
            .open(&payload.nonce(pn), &header, &packet[header.len()..])?;
        if key.is_none()
            || first & if long { 0x0c } else { 0x18 } != 0
            || changed && !previous && pn < expected
        {
            return Err(io::Error::other("Unexpected protected QUIC flags"));
        }
        Ok((pn, data, changed && !previous))
    }
}
fn recover(expected: u64, short: u64, n: usize) -> u64 {
    let window = 1u64 << (8 * n);
    let candidate = (expected & !(window - 1)) | short;
    if candidate + window / 2 <= expected && candidate < (1u64 << 62) - window {
        candidate + window
    } else if candidate > expected + window / 2 && candidate >= window {
        candidate - window
    } else {
        candidate
    }
}

pub fn initial(id: &[u8]) -> Result<(Keys, Keys)> {
    const SALT: [u8; 20] = [
        0x38, 0x76, 0x2c, 0xf7, 0xf5, 0x59, 0x34, 0xb3, 0x4d, 0x17, 0x9a, 0xe6, 0xa4, 0xc8, 0x0c,
        0xad, 0xcc, 0xbb, 0x7f, 0x0a,
    ];
    let h = Sha2::Sha256;
    let mut secret = hmac(h, &SALT, id);
    let derive = |name: &str| {
        let mut bytes = expand(h, &secret, name, 32);
        let keys = Keys::new(h, &bytes, 16);
        wipe(&mut bytes);
        keys
    };
    let client = derive("client in");
    let server = derive("server in");
    wipe(&mut secret);
    Ok((client?, server?))
}
// Public protocol constants, RFC 9001 section 5.8.
pub fn valid_retry(original_id: &[u8], retry: &[u8]) -> bool {
    const KEY: [u8; 16] = [
        0xbe, 0x0c, 0x69, 0x0b, 0x9f, 0x66, 0x57, 0x5a, 0x1d, 0x76, 0x6b, 0x54, 0xe3, 0x68, 0xc8,
        0x4e,
    ];
    const NONCE: [u8; 12] = [
        0x46, 0x15, 0x99, 0xd3, 0x5d, 0x63, 0x2b, 0xf2, 0x23, 0x98, 0x25, 0xbb,
    ];
    let Some((packet, tag)) = retry.split_last_chunk::<16>() else {
        return false;
    };
    let mut aad = vec![original_id.len() as u8];
    aad.extend_from_slice(original_id);
    aad.extend_from_slice(packet);
    AesKey::gcm(&KEY)
        .and_then(|g| g.open(&NONCE, &aad, tag))
        .is_ok()
}
#[cfg(test)]
mod tests {
    use super::*;
    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }
    #[test]
    fn packet_numbers_wrap() {
        assert_eq!(recover(0xa82f30eb, 0x9b32, 2), 0xa82f9b32);
        assert_eq!(recover(0x200, 255, 1), 511);
        assert_eq!(recover(0xffff, 1, 2), 0x10001);
    }
    #[test]
    fn application_rekey_authenticates_before_commit_and_allows_reordering() {
        let hash = Sha2::Sha256;
        let setup = || -> Result<Keys> {
            let mut k = Keys::new(hash, &[17; 32], 16)?;
            k.next = Some(Next::new(hash, 16, &[17; 32])?);
            Ok(k)
        };
        let mut a = match setup() {
            Err(e) if e.kind() == io::ErrorKind::Unsupported => return,
            other => other.unwrap(),
        };
        let mut b = setup().unwrap();
        let old = a.protect(vec![0x43], 1, b"first").unwrap();
        a.advance(2, None).unwrap();
        let new = a.protect(vec![0x43], 2, b"second").unwrap();
        let mut damaged = new.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(b.unprotect(&damaged, 1, 1).is_err());
        assert_eq!(
            b.unprotect(&new, 1, 1).unwrap(),
            (2, b"second".to_vec(), true)
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        b.advance(2, Some(deadline)).unwrap();
        assert_eq!(
            b.unprotect(&old, 1, 3).unwrap(),
            (1, b"first".to_vec(), false)
        );
        b.expire(deadline);
        assert!(b.unprotect(&old, 1, 3).is_err());
        a.advance(3, None).unwrap();
        let third = a.protect(vec![0x43], 3, b"third").unwrap();
        assert_eq!(
            b.unprotect(&third, 1, 3).unwrap(),
            (3, b"third".to_vec(), true)
        );
    }
    #[test]
    fn rfc9001_appendix_a() {
        let cid = hex("8394c8f03e515708");
        let (client, server) = match initial(&cid) {
            Err(e) if e.kind() == io::ErrorKind::Unsupported => return,
            other => other.unwrap(),
        };
        let mut hello = hex(
            "060040f1010000ed0303ebf8fa56f12939b9584a3896472ec40bb863cfd3e86804fe3a47f06a2b69484c00000413011302010000c000000010000e00000b6578616d706c652e636f6dff01000100000a00080006001d0017001800100007000504616c706e000500050100000000003300260024001d00209370b2c9caa47fbabaf4559fedba753de171fa71f50f1ce15d43e994ec74d748002b0003020304000d0010000e0403050306030203080408050806002d00020101001c00024001003900320408ffffffffffffffff05048000ffff07048000ffff0801100104800075300901100f088394c8f03e51570806048000ffff",
        );
        hello.resize(1162, 0);
        let full = client
            .protect(hex("c300000001088394c8f03e5157080000449e"), 2, &hello)
            .unwrap();
        assert_eq!(full.len(), 1200);
        assert_eq!(
            Sha2::Sha256.hash(&full),
            hex("73fa0210cb4a5a17dc10b9dc98e5cc359ba1c20fe7c0e93a9e1dcb473c37e097")
        );
        let protected = hex(
            "cf000000010008f067a5502a4262b5004075c0d95a482cd0991cd25b0aac406a5816b6394100f37a1c69797554780bb38cc5a99f5ede4cf73c3ec2493a1839b3dbcba3f6ea46c5b7684df3548e7ddeb9c3bf9c73cc3f3bded74b562bfb19fb84022f8ef4cdd93795d77d06edbb7aaf2f58891850abbdca3d20398c276456cbc42158407dd074ee",
        );
        let (pn, payload, _) = server.unprotect(&protected, 18, 0).unwrap();
        assert_eq!(pn, 1);
        assert_eq!(
            payload,
            hex(
                "02000000000600405a020000560303eefce7f7b37ba1d1632e96677825ddf73988cfc79825df566dc5430b9a045a1200130100002e00330024001d00209d3c940d89690b84d08a60993c144eca684d1081287c834d5311bcf32bb9da1a002b00020304"
            )
        );
        assert_eq!(
            server
                .protect(hex("c1000000010008f067a5502a4262b5004075"), pn, &payload)
                .unwrap(),
            protected
        );
        let mut retry =
            hex("ff000000010008f067a5502a4262b5746f6b656e04a265ba2eff4d829058fb3f0f2496ba");
        assert!(valid_retry(&cid, &retry));
        retry[13] ^= 1;
        assert!(!valid_retry(&cid, &retry));
    }
}
