//! Scratch-built, memory-safe LZ4 block compressor and decompressor.
//!
//! Designed for HTTP cache storage (both RAM and disk):
//! - Decompression runs at multi-GB/s with strict upper-bound checks.
//! - Compression uses an L1-resident hash table with incompressible-run
//!   acceleration and early bail-out when output fails to achieve meaningful
//!   savings.

const MIN_MATCH: usize = 4;
const LAST_LITERALS: usize = 5;
const MF_LIMIT: usize = 12;
const MAX_DISTANCE: usize = 65_535;
const HASH_LOG: u32 = 12;
const HASH_SIZE: usize = 1 << HASH_LOG;
const SKIP_TRIGGER: usize = 6;

/// Minimum payload size worth attempting LZ4 compression on.
pub const MIN_COMPRESS_BYTES: usize = 512;

#[inline]
fn read_u32_le(data: &[u8], pos: usize) -> u32 {
    u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]])
}

#[inline]
fn hash4(val: u32) -> usize {
    (val.wrapping_mul(2_654_435_761) >> (32 - HASH_LOG)) as usize
}

#[inline]
fn ext_len_bytes(val: usize) -> usize {
    if val < 15 {
        0
    } else {
        (val - 15) / 255 + 1
    }
}

#[inline]
fn write_ext_len(out: &mut Vec<u8>, mut extra: usize) {
    while extra >= 255 {
        out.push(255);
        extra -= 255;
    }
    out.push(extra as u8);
}

#[inline]
fn match_len_forward(input: &[u8], mut a: usize, mut b: usize, limit: usize) -> usize {
    let start = b;
    while b + 8 <= limit {
        let va = u64::from_le_bytes([
            input[a],
            input[a + 1],
            input[a + 2],
            input[a + 3],
            input[a + 4],
            input[a + 5],
            input[a + 6],
            input[a + 7],
        ]);
        let vb = u64::from_le_bytes([
            input[b],
            input[b + 1],
            input[b + 2],
            input[b + 3],
            input[b + 4],
            input[b + 5],
            input[b + 6],
            input[b + 7],
        ]);
        let diff = va ^ vb;
        if diff != 0 {
            let eq_bytes = (diff.trailing_zeros() / 8) as usize;
            return (b - start) + eq_bytes;
        }
        a += 8;
        b += 8;
    }
    while b < limit && input[a] == input[b] {
        a += 1;
        b += 1;
    }
    b - start
}

/// Compresses `input` into a standard LZ4 block if the compressed stream fits
/// within `max_out` bytes; returns `None` immediately on early bail-out.
pub fn compress_bounded(input: &[u8], max_out: usize) -> Option<Vec<u8>> {
    if input.len() > u32::MAX as usize {
        return None;
    }
    if input.is_empty() {
        return Some(Vec::new());
    }
    if max_out == 0 {
        return None;
    }

    let mut out = Vec::with_capacity(input.len().min(max_out).min(64 * 1024));
    let mut anchor = 0usize;

    if input.len() >= MF_LIMIT {
        let mflimit = input.len() - MF_LIMIT;
        let match_limit = input.len() - LAST_LITERALS;
        let mut table = [0u32; HASH_SIZE];
        table[hash4(read_u32_le(input, 0))] = 0;

        let mut ip = 1usize;
        let mut search_match_nb = 1usize << SKIP_TRIGGER;

        'outer: while ip <= mflimit {
            let mut candidate;
            loop {
                let val = read_u32_le(input, ip);
                let h = hash4(val);
                candidate = table[h] as usize;
                table[h] = ip as u32;

                let offset = ip.saturating_sub(candidate);
                if candidate < ip && offset <= MAX_DISTANCE && read_u32_le(input, candidate) == val
                {
                    break;
                }

                let step = search_match_nb >> SKIP_TRIGGER;
                search_match_nb = search_match_nb.saturating_add(1);
                ip = ip.saturating_add(step);
                if ip > mflimit {
                    break 'outer;
                }
            }

            // Extend match backward into the literal run when possible.
            while ip > anchor && candidate > 0 && input[ip - 1] == input[candidate - 1] {
                ip -= 1;
                candidate -= 1;
            }

            let offset = ip - candidate;
            let lit_len = ip - anchor;
            let extra_match =
                match_len_forward(input, candidate + MIN_MATCH, ip + MIN_MATCH, match_limit);
            let match_len = MIN_MATCH + extra_match;
            let ml_code = extra_match;

            let seq_len = 1 + ext_len_bytes(lit_len) + lit_len + 2 + ext_len_bytes(ml_code);
            if out.len().saturating_add(seq_len) > max_out {
                return None;
            }

            let token = ((lit_len.min(15) as u8) << 4) | (ml_code.min(15) as u8);
            out.push(token);
            if lit_len >= 15 {
                write_ext_len(&mut out, lit_len - 15);
            }
            out.extend_from_slice(&input[anchor..ip]);
            out.extend_from_slice(&(offset as u16).to_le_bytes());
            if ml_code >= 15 {
                write_ext_len(&mut out, ml_code - 15);
            }

            ip += match_len;
            anchor = ip;
            search_match_nb = 1usize << SKIP_TRIGGER;

            if ip <= mflimit {
                let back = ip - 2;
                table[hash4(read_u32_le(input, back))] = back as u32;
            }
        }
    }

    let lit_len = input.len() - anchor;
    let tail_len = 1 + ext_len_bytes(lit_len) + lit_len;
    if out.len().saturating_add(tail_len) > max_out {
        return None;
    }
    out.push((lit_len.min(15) as u8) << 4);
    if lit_len >= 15 {
        write_ext_len(&mut out, lit_len - 15);
    }
    out.extend_from_slice(&input[anchor..]);
    Some(out)
}

/// Compresses `input` only when it is large enough and shrinks by at least ~15%.
pub fn compress_if_worthwhile(input: &[u8]) -> Option<Vec<u8>> {
    if input.len() < MIN_COMPRESS_BYTES {
        return None;
    }
    let max_out = input.len().saturating_mul(85) / 100;
    compress_bounded(input, max_out)
}

/// Returns `false` for MIME types known to already be compressed (images,
/// audio/video, WOFF/WOFF2 fonts, archives) so cache writes skip needless CPU.
pub fn is_compressible_mime(content_type: Option<&str>) -> bool {
    let Some(raw) = content_type else {
        return true;
    };
    let mime = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if mime.is_empty() {
        return true;
    }
    if mime.starts_with("video/") || mime.starts_with("audio/") {
        return false;
    }
    !matches!(
        mime.as_str(),
        "image/png"
            | "image/jpeg"
            | "image/jpg"
            | "image/webp"
            | "image/avif"
            | "image/gif"
            | "image/heif"
            | "image/heic"
            | "image/jxl"
            | "font/woff"
            | "font/woff2"
            | "application/font-woff"
            | "application/font-woff2"
            | "application/zip"
            | "application/gzip"
            | "application/x-gzip"
            | "application/br"
            | "application/zstd"
            | "application/x-7z-compressed"
            | "application/x-rar-compressed"
            | "application/ogg"
            | "application/pdf"
    )
}

/// Decompresses a standard LZ4 block into an exact `expected_len` buffer,
/// bounded by `max_len` to prevent memory exhaustion / decompression bombs.
pub fn decompress(input: &[u8], expected_len: usize, max_len: usize) -> Result<Vec<u8>, &'static str> {
    if expected_len > max_len {
        return Err("LZ4 output exceeds size limit");
    }
    if expected_len == 0 {
        return if input.is_empty() || input == [0] {
            Ok(Vec::new())
        } else {
            Err("Unexpected bytes in empty LZ4 block")
        };
    }
    if input.is_empty() {
        return Err("Truncated LZ4 block");
    }

    let mut out = Vec::with_capacity(expected_len);
    let mut pos = 0usize;

    while pos < input.len() {
        let token = input[pos];
        pos += 1;

        let mut lit_len = (token >> 4) as usize;
        if lit_len == 15 {
            loop {
                let &b = input.get(pos).ok_or("Truncated LZ4 literal length")?;
                pos += 1;
                lit_len = lit_len
                    .checked_add(b as usize)
                    .ok_or("LZ4 literal length overflow")?;
                if out.len().saturating_add(lit_len) > expected_len {
                    return Err("LZ4 literal length exceeds expected output");
                }
                if b < 255 {
                    break;
                }
            }
        }

        let lit_end = pos
            .checked_add(lit_len)
            .ok_or("LZ4 literal range overflow")?;
        if lit_end > input.len() {
            return Err("Truncated LZ4 literals");
        }
        if out.len().checked_add(lit_len).is_none_or(|n| n > expected_len) {
            return Err("LZ4 literals exceed expected output");
        }
        out.extend_from_slice(&input[pos..lit_end]);
        pos = lit_end;

        if pos == input.len() {
            break;
        }

        if pos + 2 > input.len() {
            return Err("Truncated LZ4 match offset");
        }
        let offset = u16::from_le_bytes([input[pos], input[pos + 1]]) as usize;
        pos += 2;
        if offset == 0 || offset > out.len() {
            return Err("Invalid LZ4 match offset");
        }

        let mut match_len = ((token & 0x0F) as usize) + MIN_MATCH;
        if (token & 0x0F) == 15 {
            loop {
                let &b = input.get(pos).ok_or("Truncated LZ4 match length")?;
                pos += 1;
                match_len = match_len
                    .checked_add(b as usize)
                    .ok_or("LZ4 match length overflow")?;
                if out.len().saturating_add(match_len) > expected_len {
                    return Err("LZ4 match length exceeds expected output");
                }
                if b < 255 {
                    break;
                }
            }
        }

        if out
            .len()
            .checked_add(match_len)
            .is_none_or(|n| n > expected_len)
        {
            return Err("LZ4 match exceeds expected output");
        }

        let start = out.len() - offset;
        if offset >= match_len {
            out.extend_from_within(start..start + match_len);
        } else {
            let mut remaining = match_len;
            while remaining > 0 {
                let chunk = remaining.min(out.len() - start);
                out.extend_from_within(start..start + chunk);
                remaining -= chunk;
            }
        }
    }

    if out.len() != expected_len {
        return Err("LZ4 decoded length mismatch");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_small_rle_overlapping_and_large_html_js() {
        // Empty and tiny buffers
        assert_eq!(decompress(&compress_bounded(b"", 16).unwrap(), 0, 16).unwrap(), b"");
        for len in 1..=32 {
            let src: Vec<u8> = (0..len).map(|i| (i * 7 + 3) as u8).collect();
            let comp = compress_bounded(&src, src.len() + 16).unwrap();
            assert_eq!(decompress(&comp, src.len(), src.len()).unwrap(), src);
        }

        // Overlapping RLE patterns (offset 1, 2, 3, 7) and extended lengths > 270
        for pat in [
            &b"A"[..],
            &b"AB"[..],
            &b"XYZ"[..],
            &b"1234567"[..],
        ] {
            let mut src = Vec::with_capacity(4096);
            while src.len() < 4096 {
                src.extend_from_slice(pat);
            }
            let comp = compress_if_worthwhile(&src).expect("RLE must compress");
            assert!(comp.len() < src.len() / 10, "ratio too weak: {} -> {}", src.len(), comp.len());
            assert_eq!(decompress(&comp, src.len(), src.len()).unwrap(), src);
        }

        // Realistic JS/HTML bundle
        let bundle = r#"
            function renderCard(item) {
                return '<div class="card" data-id="' + item.id + '"><h2>' + item.title + '</h2><p>' + item.summary + '</p></div>';
            }
            window.__FERRUM_STATE__ = window.__FERRUM_STATE__ || { items: [], page: 1, loading: false };
        "#
        .repeat(600);
        let raw = bundle.as_bytes();
        let comp = compress_if_worthwhile(raw).expect("JS/HTML must compress");
        assert!(
            comp.len() * 3 < raw.len(),
            "expected >=3x compression on repetitive JS/HTML, got {} -> {}",
            raw.len(),
            comp.len()
        );
        assert_eq!(decompress(&comp, raw.len(), raw.len()).unwrap(), raw);

        // Long literal run (> 300 incompressible bytes) followed by match
        let mut mixed = Vec::new();
        let mut x: u32 = 0x1234_5678;
        for _ in 0..1024 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            mixed.push(x as u8);
        }
        let repeat_tail = b"function commonFrameworkHelper(a, b) { return a + b; }\n".repeat(80);
        mixed.extend_from_slice(&repeat_tail);
        let comp = compress_if_worthwhile(&mixed).expect("mixed buffer must compress");
        assert_eq!(decompress(&comp, mixed.len(), mixed.len()).unwrap(), mixed);
    }

    #[test]
    fn skips_incompressible_and_compressed_mimes() {
        let mut rng: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut noise = vec![0u8; 8192];
        for b in &mut noise {
            rng ^= rng >> 12;
            rng ^= rng << 25;
            rng ^= rng >> 27;
            *b = (rng.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 56) as u8;
        }
        assert!(compress_if_worthwhile(&noise).is_none());
        assert!(compress_if_worthwhile(&[b'A'; MIN_COMPRESS_BYTES - 1]).is_none());

        assert!(is_compressible_mime(Some("text/html; charset=utf-8")));
        assert!(is_compressible_mime(Some("application/javascript")));
        assert!(is_compressible_mime(Some("image/svg+xml")));
        assert!(is_compressible_mime(None));
        assert!(!is_compressible_mime(Some("image/png")));
        assert!(!is_compressible_mime(Some("image/webp")));
        assert!(!is_compressible_mime(Some("font/woff2")));
        assert!(!is_compressible_mime(Some("video/mp4")));
        assert!(!is_compressible_mime(Some("audio/mpeg")));
    }

    #[test]
    fn rejects_corrupt_truncated_and_bomb_streams() {
        assert!(decompress(&[], 10, 1024).is_err());
        assert!(decompress(&[0x10], 1, 1024).is_err()); // truncated literal
        assert!(decompress(&[0x10, b'a', 0x00, 0x00], 5, 1024).is_err()); // zero offset
        assert!(decompress(&[0x10, b'a', 0x02, 0x00], 5, 1024).is_err()); // offset > out.len()
        assert!(decompress(&[0x10, b'a', 0x01], 5, 1024).is_err()); // truncated offset
        assert!(decompress(&[0x1F, b'a', 0x01, 0x00], 100, 1024).is_err()); // truncated ext match len
        // Bomb guard: expected_len exceeds max_len
        let rle = compress_if_worthwhile(&vec![b'X'; 4096]).unwrap();
        assert!(decompress(&rle, 4096, 1024).is_err());
        // Wrong expected_len (too small or too big)
        assert!(decompress(&rle, 100, 4096).is_err());
        assert!(decompress(&rle, 8192, 8192).is_err());
    }
}
