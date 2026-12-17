//! Pure-Rust Base64 encoder and decoder (standard & URL-safe).

const ENCODE_STD: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const ENCODE_URL: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

const SKIP: u8 = 0xFE;
const INVALID: u8 = 0xFF;
const INVALID_U32: u32 = 0x8000_0000;

struct DecodeTables {
    d: [u32; 1024],
    scalar: [u8; 256],
}

/// Network decode table: accepts both standard (`+`, `/`) and URL-safe (`-`, `_`)
/// alphabets, and skips ASCII whitespace (` `, `\t`, `\n`, `\x0c`, `\r`) and `=`
/// regardless of position.
const DECODE_BOTH: DecodeTables = {
    let mut d = [INVALID_U32; 1024];
    let mut scalar = [INVALID; 256];

    let mut i = 0usize;
    while i < 256 {
        let b = i as u8;
        let val = match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        };
        if let Some(s) = val {
            let v = s as u32;
            scalar[i] = s;
            // Pack directly into little-endian output byte order (bits 0..23):
            // out[0] = (s0 << 2) | (s1 >> 4)
            // out[1] = ((s1 & 0xF) << 4) | (s2 >> 2)
            // out[2] = ((s2 & 0x3) << 6) | s3
            d[i] = v << 2;
            d[256 + i] = (v >> 4) | ((v & 0x0F) << 12);
            d[512 + i] = ((v >> 2) << 8) | ((v & 0x03) << 22);
            d[768 + i] = v << 16;
        } else if matches!(b, b' ' | b'\t' | b'\n' | b'\x0C' | b'\r' | b'=') {
            scalar[i] = SKIP;
        }
        i += 1;
    }

    DecodeTables { d, scalar }
};

/// Exact encoded byte length for `input_len` raw bytes.
#[inline]
pub const fn encoded_len(input_len: usize, omit_padding: bool) -> usize {
    if omit_padding {
        (input_len / 3) * 4
            + match input_len % 3 {
                0 => 0,
                1 => 2,
                _ => 3,
            }
    } else {
        input_len.div_ceil(3) * 4
    }
}

#[inline]
fn encode_blocks12(input: &[u8], out: &mut [u8], table: &[u8; 64]) {
    for (src, dst) in input.chunks_exact(12).zip(out.chunks_exact_mut(16)) {
        // Non-overlapping 8-byte + 4-byte loads compile to one movq+bswapq and one movl+bswapl.
        let hi = u64::from_be_bytes([
            src[0], src[1], src[2], src[3], src[4], src[5], src[6], src[7],
        ]);
        let lo = u32::from_be_bytes([src[8], src[9], src[10], src[11]]);
        let w0 = hi;
        let w1 = (hi << 32) | u64::from(lo);
        dst[0] = table[((w0 >> 58) & 63) as usize];
        dst[1] = table[((w0 >> 52) & 63) as usize];
        dst[2] = table[((w0 >> 46) & 63) as usize];
        dst[3] = table[((w0 >> 40) & 63) as usize];
        dst[4] = table[((w0 >> 34) & 63) as usize];
        dst[5] = table[((w0 >> 28) & 63) as usize];
        dst[6] = table[((w0 >> 22) & 63) as usize];
        dst[7] = table[((w0 >> 16) & 63) as usize];
        dst[8] = table[((w1 >> 42) & 63) as usize];
        dst[9] = table[((w1 >> 36) & 63) as usize];
        dst[10] = table[((w1 >> 30) & 63) as usize];
        dst[11] = table[((w1 >> 24) & 63) as usize];
        dst[12] = table[((w1 >> 18) & 63) as usize];
        dst[13] = table[((w1 >> 12) & 63) as usize];
        dst[14] = table[((w1 >> 6) & 63) as usize];
        dst[15] = table[(w1 & 63) as usize];
    }
}

/// Encodes `input` into `out` using standard or URL-safe Base64 alphabet and optional padding.
/// Returns the exact number of bytes written (`encoded_len(input.len(), omit_padding)`).
pub fn encode_into(input: &[u8], out: &mut [u8], url_safe: bool, omit_padding: bool) -> usize {
    let needed = encoded_len(input.len(), omit_padding);
    assert!(
        out.len() >= needed,
        "base64 output buffer too small: need {needed}, got {}",
        out.len()
    );
    let table = if url_safe { ENCODE_URL } else { ENCODE_STD };
    let out = &mut out[..needed];

    let full12 = input.len() / 12;
    let (in12, in_rest) = input.split_at(full12 * 12);
    let (out16, out_rest) = out.split_at_mut(full12 * 16);
    encode_blocks12(in12, out16, table);

    let full3 = in_rest.len() / 3;
    let (in3, rem) = in_rest.split_at(full3 * 3);
    let (out4, out_tail) = out_rest.split_at_mut(full3 * 4);
    for (src, dst) in in3.chunks_exact(3).zip(out4.chunks_exact_mut(4)) {
        let n = ((src[0] as usize) << 16) | ((src[1] as usize) << 8) | (src[2] as usize);
        dst[0] = table[(n >> 18) & 63];
        dst[1] = table[(n >> 12) & 63];
        dst[2] = table[(n >> 6) & 63];
        dst[3] = table[n & 63];
    }
    match rem {
        [b0] => {
            let n = (*b0 as usize) << 16;
            out_tail[0] = table[(n >> 18) & 63];
            out_tail[1] = table[(n >> 12) & 63];
            if !omit_padding {
                out_tail[2] = b'=';
                out_tail[3] = b'=';
            }
        }
        [b0, b1] => {
            let n = ((*b0 as usize) << 16) | ((*b1 as usize) << 8);
            out_tail[0] = table[(n >> 18) & 63];
            out_tail[1] = table[(n >> 12) & 63];
            out_tail[2] = table[(n >> 6) & 63];
            if !omit_padding {
                out_tail[3] = b'=';
            }
        }
        _ => {}
    }
    needed
}

/// Encodes `input` into a `String` using the selected alphabet and padding option in one pass.
pub fn encode_with_options(input: &[u8], url_safe: bool, omit_padding: bool) -> String {
    let needed = encoded_len(input.len(), omit_padding);
    if needed == 0 {
        return String::new();
    }
    let mut out = Vec::with_capacity(needed);
    if needed <= 64 {
        let mut buf = [0u8; 64];
        let n = encode_into(input, &mut buf[..needed], url_safe, omit_padding);
        out.extend_from_slice(&buf[..n]);
    } else {
        // 144 raw bytes -> 192 encoded bytes (12 blocks of 12 -> 16), reusing one L1 stack buffer
        // to avoid zero-initializing a large heap allocation before overwriting it.
        let mut buf = [0u8; 192];
        let table = if url_safe { ENCODE_URL } else { ENCODE_STD };
        let mut chunks = input.chunks_exact(144);
        for chunk in &mut chunks {
            encode_blocks12(chunk, &mut buf, table);
            out.extend_from_slice(&buf);
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let rem_len = encoded_len(rem.len(), omit_padding);
            let n = encode_into(rem, &mut buf[..rem_len], url_safe, omit_padding);
            out.extend_from_slice(&buf[..n]);
        }
    }
    debug_assert_eq!(out.len(), needed);
    // SAFETY: `encode_into` and `encode_blocks12` write only ASCII bytes from
    // `ENCODE_STD`/`ENCODE_URL` and `b'='`.
    unsafe { String::from_utf8_unchecked(out) }
}

pub fn encode(input: &[u8]) -> String {
    encode_with_options(input, false, false)
}

#[inline]
fn decode_block16_into(src: &[u8], dst: &mut [u8]) -> bool {
    let d = &DECODE_BOTH.d;
    let n0 = d[src[0] as usize]
        | d[256 + src[1] as usize]
        | d[512 + src[2] as usize]
        | d[768 + src[3] as usize];
    let n1 = d[src[4] as usize]
        | d[256 + src[5] as usize]
        | d[512 + src[6] as usize]
        | d[768 + src[7] as usize];
    let n2 = d[src[8] as usize]
        | d[256 + src[9] as usize]
        | d[512 + src[10] as usize]
        | d[768 + src[11] as usize];
    let n3 = d[src[12] as usize]
        | d[256 + src[13] as usize]
        | d[512 + src[14] as usize]
        | d[768 + src[15] as usize];
    if ((n0 | n1 | n2 | n3) & INVALID_U32) != 0 {
        return false;
    }
    let w0 = n0 | (n1 << 24);
    let w1 = (n1 >> 8) | (n2 << 16);
    let w2 = (n2 >> 16) | (n3 << 8);
    dst[0..4].copy_from_slice(&w0.to_le_bytes());
    dst[4..8].copy_from_slice(&w1.to_le_bytes());
    dst[8..12].copy_from_slice(&w2.to_le_bytes());
    true
}

#[inline]
fn decode_block4(src: &[u8]) -> Option<[u8; 3]> {
    let d = &DECODE_BOTH.d;
    let n = d[src[0] as usize]
        | d[256 + src[1] as usize]
        | d[512 + src[2] as usize]
        | d[768 + src[3] as usize];
    if (n & INVALID_U32) != 0 {
        return None;
    }
    let b = n.to_le_bytes();
    Some([b[0], b[1], b[2]])
}

#[inline]
const fn decode_max_len(input_len: usize) -> usize {
    (input_len / 4) * 3 + ((input_len % 4) * 3) / 4
}

/// Decodes forgiving network Base64 (both standard and URL alphabets, skipping ASCII whitespace
/// and `=` anywhere) into `out`, returning the number of bytes written.
#[cfg(test)]
fn decode_into(input: &str, out: &mut [u8]) -> Result<usize, String> {
    let bytes = input.as_bytes();
    let mut i = 0;
    let mut written = 0;
    let mut acc = 0u32;
    let mut digits = 0u8;

    while i < bytes.len() {
        if digits == 0 {
            loop {
                let blocks = ((bytes.len() - i) / 16).min((out.len() - written) / 12);
                if blocks > 0 {
                    let mut done = 0usize;
                    let in_slice = &bytes[i..i + blocks * 16];
                    let out_slice = &mut out[written..written + blocks * 12];
                    for (src, dst) in in_slice.chunks_exact(16).zip(out_slice.chunks_exact_mut(12)) {
                        if !decode_block16_into(src, dst) {
                            break;
                        }
                        done += 1;
                    }
                    i += done * 16;
                    written += done * 12;
                }
                while bytes.len() - i >= 4 && out.len() - written >= 3 {
                    if let Some(block) = decode_block4(&bytes[i..i + 4]) {
                        out[written..written + 3].copy_from_slice(&block);
                        written += 3;
                        i += 4;
                    } else {
                        break;
                    }
                }
                let before = i;
                while i < bytes.len() && DECODE_BOTH.scalar[bytes[i] as usize] == SKIP {
                    i += 1;
                }
                if i == before || i == bytes.len() {
                    break;
                }
            }
            if i == bytes.len() {
                break;
            }
        }
        let b = bytes[i];
        i += 1;
        let v = DECODE_BOTH.scalar[b as usize];
        if v < 64 {
            acc = (acc << 6) | u32::from(v);
            digits += 1;
            if digits == 4 {
                assert!(out.len() - written >= 3);
                out[written..written + 3].copy_from_slice(&acc.to_be_bytes()[1..]);
                written += 3;
                acc = 0;
                digits = 0;
            }
        } else if v == SKIP {
            continue;
        } else {
            return Err(format!("Invalid Base64 character: 0x{b:02X}"));
        }
    }

    match digits {
        0 => {}
        2 => {
            assert!(out.len() - written >= 1);
            out[written] = ((acc >> 4) & 0xFF) as u8;
            written += 1;
        }
        3 => {
            assert!(out.len() - written >= 2);
            let n = acc >> 2;
            out[written] = ((n >> 8) & 0xFF) as u8;
            out[written + 1] = (n & 0xFF) as u8;
            written += 2;
        }
        _ => return Err(String::from("Invalid Base64 length")),
    }
    Ok(written)
}

pub fn decode(input: &str) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(decode_max_len(bytes.len()));
    let mut i = 0;
    let mut acc = 0u32;
    let mut digits = 0u8;

    while i < bytes.len() {
        if digits == 0 {
            loop {
                let mut done = 0usize;
                for src in bytes[i..].chunks_exact(16) {
                    let mut block = [0u8; 12];
                    if !decode_block16_into(src, &mut block) {
                        break;
                    }
                    out.extend_from_slice(&block);
                    done += 1;
                }
                i += done * 16;
                let mut done4 = 0usize;
                for src in bytes[i..].chunks_exact(4) {
                    if let Some(block) = decode_block4(src) {
                        out.extend_from_slice(&block);
                        done4 += 1;
                    } else {
                        break;
                    }
                }
                i += done4 * 4;
                let before = i;
                while i < bytes.len() && DECODE_BOTH.scalar[bytes[i] as usize] == SKIP {
                    i += 1;
                }
                if i == before || i == bytes.len() {
                    break;
                }
            }
            if i == bytes.len() {
                break;
            }
        }
        let b = bytes[i];
        i += 1;
        let v = DECODE_BOTH.scalar[b as usize];
        if v < 64 {
            acc = (acc << 6) | u32::from(v);
            digits += 1;
            if digits == 4 {
                out.extend_from_slice(&acc.to_be_bytes()[1..]);
                acc = 0;
                digits = 0;
            }
        } else if v == SKIP {
            continue;
        } else {
            return Err(format!("Invalid Base64 character: 0x{b:02X}"));
        }
    }

    match digits {
        0 => {}
        2 => out.push(((acc >> 4) & 0xFF) as u8),
        3 => {
            let n = acc >> 2;
            out.push(((n >> 8) & 0xFF) as u8);
            out.push((n & 0xFF) as u8);
        }
        _ => return Err(String::from("Invalid Base64 length")),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint::black_box;
    use std::time::Instant;

    fn encode_ref(input: &[u8]) -> String {
        let mut out = String::with_capacity(((input.len() + 2) / 3) * 4);
        let mut chunks = input.chunks_exact(3);
        for c in &mut chunks {
            let n = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32);
            out.push(ENCODE_STD[((n >> 18) & 63) as usize] as char);
            out.push(ENCODE_STD[((n >> 12) & 63) as usize] as char);
            out.push(ENCODE_STD[((n >> 6) & 63) as usize] as char);
            out.push(ENCODE_STD[(n & 63) as usize] as char);
        }
        let rem = chunks.remainder();
        if rem.len() == 1 {
            let n = (rem[0] as u32) << 16;
            out.push(ENCODE_STD[((n >> 18) & 63) as usize] as char);
            out.push(ENCODE_STD[((n >> 12) & 63) as usize] as char);
            out.push('=');
            out.push('=');
        } else if rem.len() == 2 {
            let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
            out.push(ENCODE_STD[((n >> 18) & 63) as usize] as char);
            out.push(ENCODE_STD[((n >> 12) & 63) as usize] as char);
            out.push(ENCODE_STD[((n >> 6) & 63) as usize] as char);
            out.push('=');
        }
        out
    }

    fn encode_options_ref(input: &[u8], url_safe: bool, omit_padding: bool) -> String {
        let mut b = encode_ref(input);
        if omit_padding {
            while b.ends_with('=') {
                b.pop();
            }
        }
        if url_safe {
            b.replace('+', "-").replace('/', "_")
        } else {
            b
        }
    }

    fn decode_ref(input: &str) -> Result<Vec<u8>, String> {
        fn decode_val(b: u8) -> Option<u8> {
            match b {
                b'A'..=b'Z' => Some(b - b'A'),
                b'a'..=b'z' => Some(b - b'a' + 26),
                b'0'..=b'9' => Some(b - b'0' + 52),
                b'+' | b'-' => Some(62),
                b'/' | b'_' => Some(63),
                _ => None,
            }
        }
        let mut clean = Vec::with_capacity(input.len());
        for b in input.bytes() {
            if b.is_ascii_whitespace() || b == b'=' {
                continue;
            }
            let val =
                decode_val(b).ok_or_else(|| format!("Invalid Base64 character: 0x{b:02X}"))?;
            clean.push(val);
        }
        let mut out = Vec::with_capacity((clean.len() * 3) / 4);
        let mut chunks = clean.chunks_exact(4);
        for c in &mut chunks {
            let n = ((c[0] as u32) << 18)
                | ((c[1] as u32) << 12)
                | ((c[2] as u32) << 6)
                | (c[3] as u32);
            out.push(((n >> 16) & 0xFF) as u8);
            out.push(((n >> 8) & 0xFF) as u8);
            out.push((n & 0xFF) as u8);
        }
        let rem = chunks.remainder();
        match rem.len() {
            0 => {}
            2 => {
                let n = ((rem[0] as u32) << 18) | ((rem[1] as u32) << 12);
                out.push(((n >> 16) & 0xFF) as u8);
            }
            3 => {
                let n =
                    ((rem[0] as u32) << 18) | ((rem[1] as u32) << 12) | ((rem[2] as u32) << 6);
                out.push(((n >> 16) & 0xFF) as u8);
                out.push(((n >> 8) & 0xFF) as u8);
            }
            _ => return Err(String::from("Invalid Base64 length")),
        }
        Ok(out)
    }

    fn seeded_bytes(seed: u64, len: usize) -> Vec<u8> {
        let mut x = seed ^ 0x9E37_79B9_7F4A_7C15;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect()
    }

    #[test]
    fn rfc4648_vectors_match_reference() {
        let vectors: &[(&[u8], &str)] = &[
            (b"", ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
        ];
        for &(raw, expected) in vectors {
            assert_eq!(encode(raw), expected);
            assert_eq!(encode(raw), encode_ref(raw));
            assert_eq!(decode(expected).unwrap(), raw);
            assert_eq!(decode(expected), decode_ref(expected));
        }
    }

    #[test]
    fn encode_and_decode_differential_lengths_and_guard_bytes() {
        const GUARD: u8 = 0xA5;
        const LEAD: usize = 32;
        const TRAIL: usize = 32;

        let mut lengths: Vec<usize> = (0..=100).collect();
        lengths.extend_from_slice(&[
            143, 144, 145, 191, 192, 193, 255, 256, 257, 511, 512, 4095, 4096, 4097,
        ]);

        for &len in &lengths {
            let raw = seeded_bytes(0xC0DE_0000 + len as u64, len);
            for url_safe in [false, true] {
                for omit_padding in [false, true] {
                    let expected = encode_options_ref(&raw, url_safe, omit_padding);
                    let got = encode_with_options(&raw, url_safe, omit_padding);
                    assert_eq!(
                        got, expected,
                        "encode_with_options mismatch len={len} url={url_safe} omit={omit_padding}"
                    );

                    // Guard-byte check on encode_into
                    let needed = encoded_len(len, omit_padding);
                    assert_eq!(needed, expected.len());
                    let mut buf = vec![GUARD; LEAD + needed + TRAIL];
                    let written =
                        encode_into(&raw, &mut buf[LEAD..LEAD + needed], url_safe, omit_padding);
                    assert_eq!(written, needed);
                    assert!(buf[..LEAD].iter().all(|&b| b == GUARD));
                    assert_eq!(&buf[LEAD..LEAD + needed], expected.as_bytes());
                    assert!(buf[LEAD + needed..].iter().all(|&b| b == GUARD));

                    // Network decode roundtrip & guard-byte check
                    let dec_ref = decode_ref(&got);
                    let dec_new = decode(&got);
                    assert_eq!(
                        dec_new, dec_ref,
                        "decode mismatch len={len} url={url_safe} omit={omit_padding}"
                    );
                    assert_eq!(dec_new.as_deref().unwrap(), raw.as_slice());

                    let max_dec = decode_max_len(got.len());
                    let mut dec_buf = vec![GUARD; LEAD + max_dec + TRAIL];
                    let dec_written =
                        decode_into(&got, &mut dec_buf[LEAD..LEAD + max_dec]).unwrap();
                    assert_eq!(dec_written, len);
                    assert!(dec_buf[..LEAD].iter().all(|&b| b == GUARD));
                    assert_eq!(&dec_buf[LEAD..LEAD + dec_written], raw.as_slice());
                    assert!(dec_buf[LEAD + max_dec..].iter().all(|&b| b == GUARD));
                }
            }
        }
    }

    #[test]
    fn decode_preserves_forgiving_network_contract_and_error_precedence() {
        let cases = [
            "",
            "   \t\r\n\x0C  ",
            "====",
            "=Z=g==",
            "Zm=9v",
            "+/-_",
            "-_+/",
            "A",
            "A===",
            "A!",
            "A=!",
            "Zg=",
            "Zg===",
            "QUJD\r\nYWJj\tZGVm\x0C Z2hp",
            "Q U J D Y W J j Z G V m",
            "AAAAAAAAAAAAAAAA!BBBBBBBBBBBBBBBB",
            "AAAAAAAAAAAAAAAA=BBBBBBBBBBBBBBBB",
            "AAAAAAAAAAAAAAAA\nBBBBBBBBBBBBBBBB",
            "AAAAAAAAAAAAAAAA\u{00E9}BBBB",
            "AB==", // non-zero trailing bits allowed in network decode
            "ABC=",
            "QUJDUV====",
        ];
        for case in cases {
            assert_eq!(decode(case), decode_ref(case), "case={case:?}");
        }

        // Sweep every single ASCII byte (0..=127) at every offset inside a 32-byte base64 payload.
        let base = encode(&seeded_bytes(0x5151_2222, 24)); // 32 chars
        for pos in 0..base.len() {
            for b in 0u8..=127 {
                let mut mutated = base.as_bytes().to_vec();
                mutated[pos] = b;
                let s = std::str::from_utf8(&mutated).unwrap();
                assert_eq!(decode(s), decode_ref(s), "pos={pos} byte=0x{b:02X}");
            }
        }

        // Non-ASCII UTF-8 characters at various positions (including block boundaries 0, 15, 16, 17).
        for pos in [0, 1, 3, 4, 15, 16, 17, 31, 32] {
            let mut s = base.clone();
            s.insert(pos, 'é');
            assert_eq!(decode(&s), decode_ref(&s), "non-ascii at pos={pos}");
        }
    }

    #[test]
    #[ignore = "CPU timing for release builds (§7.4)"]
    fn base64_net_benchmark() {
        let sizes = [0usize, 16, 256, 4096, 1_048_576];
        let pairs = 11usize;

        for &size in &sizes {
            let raw = seeded_bytes(0xB45E_6400 + size as u64, size);
            let encoded = encode(&raw);
            assert_eq!(encoded, encode_ref(&raw));
            assert_eq!(decode(&encoded).unwrap(), raw);
            assert_eq!(decode_ref(&encoded).unwrap(), raw);

            let iters = match size {
                0..=256 => 20_000,
                4096 => 2_000,
                _ => 20,
            };

            // Warmup
            for _ in 0..3 {
                black_box(encode(black_box(&raw)));
                black_box(encode_ref(black_box(&raw)));
                black_box(decode(black_box(&encoded)).unwrap());
                black_box(decode_ref(black_box(&encoded)).unwrap());
            }

            // Encode AB/BA pairs
            let mut enc_old = Vec::with_capacity(pairs);
            let mut enc_new = Vec::with_capacity(pairs);
            for p in 0..pairs {
                let run_old = || {
                    let t0 = Instant::now();
                    for _ in 0..iters {
                        black_box(encode_ref(black_box(&raw)));
                    }
                    t0.elapsed().as_nanos() as f64 / iters as f64
                };
                let run_new = || {
                    let t0 = Instant::now();
                    for _ in 0..iters {
                        black_box(encode(black_box(&raw)));
                    }
                    t0.elapsed().as_nanos() as f64 / iters as f64
                };
                if p % 2 == 0 {
                    enc_old.push(run_old());
                    enc_new.push(run_new());
                } else {
                    enc_new.push(run_new());
                    enc_old.push(run_old());
                }
            }

            // Decode AB/BA pairs
            let mut dec_old = Vec::with_capacity(pairs);
            let mut dec_new = Vec::with_capacity(pairs);
            for p in 0..pairs {
                let run_old = || {
                    let t0 = Instant::now();
                    for _ in 0..iters {
                        black_box(decode_ref(black_box(&encoded)).unwrap());
                    }
                    t0.elapsed().as_nanos() as f64 / iters as f64
                };
                let run_new = || {
                    let t0 = Instant::now();
                    for _ in 0..iters {
                        black_box(decode(black_box(&encoded)).unwrap());
                    }
                    t0.elapsed().as_nanos() as f64 / iters as f64
                };
                if p % 2 == 0 {
                    dec_old.push(run_old());
                    dec_new.push(run_new());
                } else {
                    dec_new.push(run_new());
                    dec_old.push(run_old());
                }
            }

            let stats = |mut v: Vec<f64>| {
                v.sort_by(|a, b| a.total_cmp(b));
                let med = v[v.len() / 2];
                let iqr = v[(v.len() * 3) / 4] - v[v.len() / 4];
                (med, iqr)
            };
            let (eo_m, eo_iqr) = stats(enc_old);
            let (en_m, en_iqr) = stats(enc_new);
            let (do_m, do_iqr) = stats(dec_old);
            let (dn_m, dn_iqr) = stats(dec_new);
            println!(
                "ferrum_net encode size={size}B: old={eo_m:.1}ns (IQR {eo_iqr:.1}ns) new={en_m:.1}ns (IQR {en_iqr:.1}ns) speedup={:.2}x",
                eo_m / en_m.max(1e-9)
            );
            println!(
                "ferrum_net decode size={size}B: old={do_m:.1}ns (IQR {do_iqr:.1}ns) new={dn_m:.1}ns (IQR {dn_iqr:.1}ns) speedup={:.2}x",
                do_m / dn_m.max(1e-9)
            );
        }
    }
}
