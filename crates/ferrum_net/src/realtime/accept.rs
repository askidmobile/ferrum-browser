//! RFC 6455 section 4 handshake. SHA-1 is only the fixed protocol
//! transformation of the 24-byte public challenge, not a security digest.
use crate::base64;

pub fn websocket_accept(key: &str) -> String {
    if key.len() != 24 {
        return String::new();
    }
    let mut padded = [0u8; 128];
    padded[..24].copy_from_slice(key.as_bytes());
    padded[24..60].copy_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    padded[60] = 0x80;
    padded[120..].copy_from_slice(&(60u64 * 8).to_be_bytes());
    let mut state = [
        0x67452301u32,
        0xefcdab89,
        0x98badcfe,
        0x10325476,
        0xc3d2e1f0,
    ];
    for block in padded.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (dst, word) in w.iter_mut().zip(block.chunks_exact(4)) {
            *dst = u32::from_be_bytes(word.try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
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
    let hash: Vec<_> = state.into_iter().flat_map(u32::to_be_bytes).collect();
    base64::encode(&hash)
}

#[test]
fn rfc6455_challenge() {
    assert_eq!(
        websocket_accept("dGhlIHNhbXBsZSBub25jZQ=="),
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
}
