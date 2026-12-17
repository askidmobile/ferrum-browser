//! Portable JavaScript lexical byte scanners and safe dispatch into
//! `ferrum_platform::js_kernels`.
//!
//! All architecture-specific inline assembly, SIMD intrinsics, and runtime CPU
//! capability checks live exclusively in `ferrum_platform::js_kernels`. This
//! module contains only safe, platform-independent Rust:
//! - portable reference implementations (`scan_*_scalar`)
//! - safe dispatchers combining any hardware-accelerated prefix with the
//!   portable scalar tail (`scan_*`)
//! - exhaustive differential tests comparing reference, dispatcher, and direct
//!   platform kernels.

use ferrum_platform::js_kernels;
#[cfg(test)]
use ferrum_platform::js_kernels::KernelBackend;

/// Returns the active scanner backend for sufficiently long inputs in this build.
#[inline]
#[cfg(test)]
pub(crate) fn active_backend() -> KernelBackend {
    js_kernels::active_scanner_backend()
}

/// Portable reference: skips ASCII whitespace (`\t`, `\n`, `\x0B`, `\x0C`, `\r`, `' '`)
/// and returns `(bytes_skipped, saw_lf_or_cr)`.
#[inline]
pub(crate) fn scan_whitespace_scalar(bytes: &[u8]) -> (usize, bool) {
    let mut i = 0;
    let mut saw_nl = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b' ' || b == b'\t' || b == 0x0b || b == 0x0c {
            i += 1;
        } else if b == b'\n' || b == b'\r' {
            saw_nl = true;
            i += 1;
        } else {
            break;
        }
    }
    (i, saw_nl)
}

/// Portable reference: length of contiguous ASCII identifier continuation run `[A-Za-z0-9_$]`.
#[inline]
pub(crate) fn scan_ascii_ident_scalar(bytes: &[u8]) -> usize {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'$' {
            i += 1;
        } else {
            break;
        }
    }
    i
}

/// Portable reference: length of contiguous string-literal bytes before `quote`, `\`, `\n`, or `\r`.
#[inline]
pub(crate) fn scan_string_run_scalar(bytes: &[u8], quote: u8) -> usize {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == quote || b == b'\\' || b == b'\n' || b == b'\r' {
            break;
        }
        i += 1;
    }
    i
}

/// Portable reference: length of single-line comment bytes before `\n`, `\r`, or `0xE2`
/// (UTF-8 lead byte of U+2028/U+2029).
#[inline]
pub(crate) fn scan_line_comment_scalar(bytes: &[u8]) -> usize {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' || b == b'\r' || b == 0xe2 {
            break;
        }
        i += 1;
    }
    i
}

/// Portable reference: length of template literal text bytes before `` ` ``, `\`, `$`, or `\r`.
#[inline]
pub(crate) fn scan_template_run_scalar(bytes: &[u8]) -> usize {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'`' || b == b'\\' || b == b'$' || b == b'\r' {
            break;
        }
        i += 1;
    }
    i
}

const BLOCK_COMMENT_STOP: [u8; 256] = {
    let mut t = [0u8; 256];
    t[b'*' as usize] = 1;
    t[b'\n' as usize] = 1;
    t[b'\r' as usize] = 1;
    t[0xe2usize] = 1;
    t
};

/// Portable reference: length of block comment bytes before `*`, `\n`, `\r`, or `0xE2`
/// (UTF-8 lead byte of U+2028/U+2029).
///
/// Uses endian-independent 8-byte SWAR (`u64::from_le_bytes`) for `>= 8`-byte runs
/// and a 256-byte LUT for the `< 8`-byte tail.
#[inline]
pub(crate) fn scan_block_comment_scalar(bytes: &[u8]) -> usize {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    const C_STAR: u64 = LO * b'*' as u64;
    const C_LF: u64 = LO * b'\n' as u64;
    const C_CR: u64 = LO * b'\r' as u64;
    const C_E2: u64 = LO * 0xe2u64;

    let mut i = 0;
    let (chunks, _) = bytes.as_chunks::<8>();
    for chunk in chunks {
        let w = u64::from_le_bytes(*chunk);
        let x0 = w ^ C_STAR;
        let x1 = w ^ C_LF;
        let x2 = w ^ C_CR;
        let x3 = w ^ C_E2;
        let m = ((x0.wrapping_sub(LO) & !x0)
            | (x1.wrapping_sub(LO) & !x1)
            | (x2.wrapping_sub(LO) & !x2)
            | (x3.wrapping_sub(LO) & !x3))
            & HI;
        if m != 0 {
            return i + (m.trailing_zeros() as usize >> 3);
        }
        i += 8;
    }
    while i < bytes.len() {
        if BLOCK_COMMENT_STOP[bytes[i] as usize] != 0 {
            break;
        }
        i += 1;
    }
    i
}

/// Safe dispatcher: skips ASCII whitespace and tracks `\n`/`\r`.
#[inline]
pub(crate) fn scan_whitespace(bytes: &[u8]) -> (usize, bool) {
    if let Some((n, nl)) = js_kernels::try_scan_whitespace_prefix(bytes) {
        let (tail, tail_nl) = scan_whitespace_scalar(&bytes[n..]);
        return (n + tail, nl | tail_nl);
    }
    scan_whitespace_scalar(bytes)
}

/// Safe dispatcher: scans contiguous `[A-Za-z0-9_$]` bytes.
#[inline]
pub(crate) fn scan_ascii_ident(bytes: &[u8]) -> usize {
    if let Some(n) = js_kernels::try_scan_ascii_ident_prefix(bytes) {
        return n + scan_ascii_ident_scalar(&bytes[n..]);
    }
    scan_ascii_ident_scalar(bytes)
}

/// Safe dispatcher: scans contiguous string-literal bytes stopping at `quote`, `\`, `\n`, `\r`.
#[inline]
pub(crate) fn scan_string_run(bytes: &[u8], quote: u8) -> usize {
    if let Some(n) = js_kernels::try_scan_string_run_prefix(bytes, quote) {
        return n + scan_string_run_scalar(&bytes[n..], quote);
    }
    scan_string_run_scalar(bytes, quote)
}

/// Safe dispatcher: scans single-line comment bytes stopping at `\n`, `\r`, or `0xE2`.
#[inline]
pub(crate) fn scan_line_comment(bytes: &[u8]) -> usize {
    if let Some(n) = js_kernels::try_scan_line_comment_prefix(bytes) {
        return n + scan_line_comment_scalar(&bytes[n..]);
    }
    scan_line_comment_scalar(bytes)
}

/// Safe dispatcher: scans template-literal bytes stopping at `` ` ``, `\`, `$`, `\r`.
#[inline]
pub(crate) fn scan_template_run(bytes: &[u8]) -> usize {
    if let Some(n) = js_kernels::try_scan_template_run_prefix(bytes) {
        return n + scan_template_run_scalar(&bytes[n..]);
    }
    scan_template_run_scalar(bytes)
}

/// Safe dispatcher: scans block-comment bytes stopping at `*`, `\n`, `\r`, or `0xE2`.
#[inline]
pub(crate) fn scan_block_comment(bytes: &[u8]) -> usize {
    if let Some(n) = js_kernels::try_scan_block_comment_prefix(bytes) {
        return n + scan_block_comment_scalar(&bytes[n..]);
    }
    scan_block_comment_scalar(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::{JsTok, tokenize_js};

    struct XorShift64(u64);

    impl XorShift64 {
        fn new(seed: u64) -> Self {
            Self(seed)
        }
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn next_u8(&mut self) -> u8 {
            (self.next_u64() >> 56) as u8
        }
        fn next_usize(&mut self, bound: usize) -> usize {
            (self.next_u64() as usize) % bound
        }
    }

    fn build_mode() -> &'static str {
        if cfg!(feature = "portable-kernels") {
            "portable-kernels"
        } else {
            "default"
        }
    }

    fn expected_backend_for_len(len: usize) -> KernelBackend {
        js_kernels::select_scanner_backend(len, js_kernels::has_simd_scanners())
    }

    fn check_all_five(
        slice: &[u8],
        ctx_label: &str,
        seed: Option<u64>,
        offset: usize,
    ) {
        let mode = build_mode();
        let hw_backend = active_backend();
        let expected_backend = expected_backend_for_len(slice.len());

        // 1. Whitespace scanner
        let ws_ref = scan_whitespace_scalar(slice);
        let ws_disp = scan_whitespace(slice);
        let (ws_direct, ws_backend) = match js_kernels::try_scan_whitespace_prefix(slice) {
            Some((n, nl)) => {
                let (t, tnl) = scan_whitespace_scalar(&slice[n..]);
                ((n + t, nl | tnl), hw_backend)
            }
            None => (scan_whitespace_scalar(slice), KernelBackend::Portable),
        };
        assert_eq!(
            ws_backend, expected_backend,
            "whitespace backend mismatch ({ctx_label}) seed={seed:?} mode={mode} offset={offset} len={}",
            slice.len()
        );
        assert_eq!(
            ws_disp, ws_ref,
            "whitespace dispatcher mismatch ({ctx_label}) seed={seed:?} mode={mode} backend={ws_backend:?} offset={offset} len={} input={slice:02x?}",
            slice.len()
        );
        assert_eq!(
            ws_direct, ws_ref,
            "whitespace direct kernel mismatch ({ctx_label}) seed={seed:?} mode={mode} backend={ws_backend:?} offset={offset} len={} input={slice:02x?}",
            slice.len()
        );

        // 2. ASCII identifier scanner
        let id_ref = scan_ascii_ident_scalar(slice);
        let id_disp = scan_ascii_ident(slice);
        let (id_direct, id_backend) = match js_kernels::try_scan_ascii_ident_prefix(slice) {
            Some(n) => (n + scan_ascii_ident_scalar(&slice[n..]), hw_backend),
            None => (scan_ascii_ident_scalar(slice), KernelBackend::Portable),
        };
        assert_eq!(
            id_backend, expected_backend,
            "ident backend mismatch ({ctx_label}) seed={seed:?} mode={mode} offset={offset} len={}",
            slice.len()
        );
        assert_eq!(
            id_disp, id_ref,
            "ident dispatcher mismatch ({ctx_label}) seed={seed:?} mode={mode} backend={id_backend:?} offset={offset} len={} input={slice:02x?}",
            slice.len()
        );
        assert_eq!(
            id_direct, id_ref,
            "ident direct kernel mismatch ({ctx_label}) seed={seed:?} mode={mode} backend={id_backend:?} offset={offset} len={} input={slice:02x?}",
            slice.len()
        );

        // 3. String run scanner (single and double quotes)
        for quote in [b'\'', b'"'] {
            let s_ref = scan_string_run_scalar(slice, quote);
            let s_disp = scan_string_run(slice, quote);
            let (s_direct, s_backend) = match js_kernels::try_scan_string_run_prefix(slice, quote) {
                Some(n) => (
                    n + scan_string_run_scalar(&slice[n..], quote),
                    hw_backend,
                ),
                None => (scan_string_run_scalar(slice, quote), KernelBackend::Portable),
            };
            assert_eq!(
                s_backend, expected_backend,
                "string backend mismatch quote={quote:#04x} ({ctx_label}) seed={seed:?} mode={mode} offset={offset} len={}",
                slice.len()
            );
            assert_eq!(
                s_disp, s_ref,
                "string dispatcher mismatch quote={quote:#04x} ({ctx_label}) seed={seed:?} mode={mode} backend={s_backend:?} offset={offset} len={} input={slice:02x?}",
                slice.len()
            );
            assert_eq!(
                s_direct, s_ref,
                "string direct kernel mismatch quote={quote:#04x} ({ctx_label}) seed={seed:?} mode={mode} backend={s_backend:?} offset={offset} len={} input={slice:02x?}",
                slice.len()
            );
        }

        // 4. Single-line comment scanner
        let c_ref = scan_line_comment_scalar(slice);
        let c_disp = scan_line_comment(slice);
        let (c_direct, c_backend) = match js_kernels::try_scan_line_comment_prefix(slice) {
            Some(n) => (
                n + scan_line_comment_scalar(&slice[n..]),
                hw_backend,
            ),
            None => (scan_line_comment_scalar(slice), KernelBackend::Portable),
        };
        assert_eq!(
            c_backend, expected_backend,
            "line_comment backend mismatch ({ctx_label}) seed={seed:?} mode={mode} offset={offset} len={}",
            slice.len()
        );
        assert_eq!(
            c_disp, c_ref,
            "line_comment dispatcher mismatch ({ctx_label}) seed={seed:?} mode={mode} backend={c_backend:?} offset={offset} len={} input={slice:02x?}",
            slice.len()
        );
        assert_eq!(
            c_direct, c_ref,
            "line_comment direct kernel mismatch ({ctx_label}) seed={seed:?} mode={mode} backend={c_backend:?} offset={offset} len={} input={slice:02x?}",
            slice.len()
        );

        // 5. Template literal scanner
        let t_ref = scan_template_run_scalar(slice);
        let t_disp = scan_template_run(slice);
        let (t_direct, t_backend) = match js_kernels::try_scan_template_run_prefix(slice) {
            Some(n) => (
                n + scan_template_run_scalar(&slice[n..]),
                hw_backend,
            ),
            None => (scan_template_run_scalar(slice), KernelBackend::Portable),
        };
        assert_eq!(
            t_backend, expected_backend,
            "template backend mismatch ({ctx_label}) seed={seed:?} mode={mode} offset={offset} len={}",
            slice.len()
        );
        assert_eq!(
            t_disp, t_ref,
            "template dispatcher mismatch ({ctx_label}) seed={seed:?} mode={mode} backend={t_backend:?} offset={offset} len={} input={slice:02x?}",
            slice.len()
        );
        assert_eq!(
            t_direct, t_ref,
            "template direct kernel mismatch ({ctx_label}) seed={seed:?} mode={mode} backend={t_backend:?} offset={offset} len={} input={slice:02x?}",
            slice.len()
        );

        // 6. Block comment scanner (A1)
        let bc_ref = slice
            .iter()
            .position(|&b| matches!(b, b'*' | b'\n' | b'\r' | 0xe2))
            .unwrap_or(slice.len());
        let bc_scalar = scan_block_comment_scalar(slice);
        let bc_disp = scan_block_comment(slice);
        let (bc_direct, bc_backend) = match js_kernels::try_scan_block_comment_prefix(slice) {
            Some(n) => (
                n + scan_block_comment_scalar(&slice[n..]),
                hw_backend,
            ),
            None => (scan_block_comment_scalar(slice), KernelBackend::Portable),
        };
        assert_eq!(
            bc_backend, expected_backend,
            "block_comment backend mismatch ({ctx_label}) seed={seed:?} mode={mode} offset={offset} len={}",
            slice.len()
        );
        assert_eq!(
            bc_scalar, bc_ref,
            "block_comment portable SWAR mismatch ({ctx_label}) seed={seed:?} mode={mode} offset={offset} len={} input={slice:02x?}",
            slice.len()
        );
        assert_eq!(
            bc_disp, bc_ref,
            "block_comment dispatcher mismatch ({ctx_label}) seed={seed:?} mode={mode} backend={bc_backend:?} offset={offset} len={} input={slice:02x?}",
            slice.len()
        );
        assert_eq!(
            bc_direct, bc_ref,
            "block_comment direct kernel mismatch ({ctx_label}) seed={seed:?} mode={mode} backend={bc_backend:?} offset={offset} len={} input={slice:02x?}",
            slice.len()
        );
    }

    #[test]
    fn scanners_dispatch_and_portable_mode_observability() {
        let mode = build_mode();
        let ws96 = [b' '; 96];
        let id96 = [b'a'; 96];

        // Negative capability check (without forging AVX2): always selects Portable.
        for len in [0usize, 1, 15, 16, 31, 32, 33, 63, 64, 96] {
            assert_eq!(
                js_kernels::select_scanner_backend(len, false),
                KernelBackend::Portable,
                "negative AVX2 branch must pick Portable (mode={mode} len={len})"
            );
        }

        if cfg!(feature = "portable-kernels") {
            assert!(js_kernels::is_portable_mode());
            assert!(!js_kernels::has_avx2());
            assert!(!js_kernels::has_neon());
            assert_eq!(active_backend(), KernelBackend::Portable);
            assert_eq!(js_kernels::try_scan_whitespace_prefix(&ws96), None);
            assert_eq!(js_kernels::try_scan_ascii_ident_prefix(&id96), None);
            assert_eq!(js_kernels::try_scan_string_run_prefix(&id96, b'"'), None);
            assert_eq!(js_kernels::try_scan_line_comment_prefix(&id96), None);
            assert_eq!(js_kernels::try_scan_template_run_prefix(&id96), None);
            assert_eq!(js_kernels::try_scan_block_comment_prefix(&id96), None);
        } else if js_kernels::has_simd_scanners() {
            assert!(!js_kernels::is_portable_mode());
            let expected_hw = if js_kernels::has_avx2() {
                KernelBackend::Avx2
            } else {
                KernelBackend::Neon
            };
            let min_len = js_kernels::scanner_simd_min_len();
            assert_eq!(active_backend(), expected_hw);
            assert_eq!(js_kernels::try_scan_whitespace_prefix(&ws96), Some((96, false)));
            assert_eq!(js_kernels::try_scan_ascii_ident_prefix(&id96), Some(96));
            assert_eq!(js_kernels::try_scan_string_run_prefix(&id96, b'"'), Some(96));
            assert_eq!(js_kernels::try_scan_line_comment_prefix(&id96), Some(96));
            assert_eq!(js_kernels::try_scan_template_run_prefix(&id96), Some(96));
            assert_eq!(js_kernels::try_scan_block_comment_prefix(&id96), Some(96));
            // Short inputs (< min_len) fall back to portable even with hardware SIMD.
            assert_eq!(js_kernels::try_scan_whitespace_prefix(&ws96[..min_len - 1]), None);
            assert_eq!(js_kernels::try_scan_ascii_ident_prefix(&id96[..min_len - 1]), None);
            assert_eq!(js_kernels::try_scan_string_run_prefix(&id96[..min_len - 1], b'"'), None);
            assert_eq!(js_kernels::try_scan_line_comment_prefix(&id96[..min_len - 1]), None);
            assert_eq!(js_kernels::try_scan_template_run_prefix(&id96[..min_len - 1]), None);
            assert_eq!(js_kernels::try_scan_block_comment_prefix(&id96[..min_len - 1]), None);
        } else {
            assert_eq!(active_backend(), KernelBackend::Portable);
            assert_eq!(js_kernels::try_scan_whitespace_prefix(&ws96), None);
            assert_eq!(js_kernels::try_scan_ascii_ident_prefix(&id96), None);
            assert_eq!(js_kernels::try_scan_string_run_prefix(&id96, b'"'), None);
            assert_eq!(js_kernels::try_scan_line_comment_prefix(&id96), None);
            assert_eq!(js_kernels::try_scan_template_run_prefix(&id96), None);
            assert_eq!(js_kernels::try_scan_block_comment_prefix(&id96), None);
        }
    }

    #[test]
    fn all_five_scanners_match_scalar_for_all_256_bytes_at_positions_0_to_64() {
        let mode = build_mode();
        let backend = active_backend();

        for pos in 0..=64usize {
            // 1. Whitespace scanner: all 256 byte values at `pos`, plus flag leak tests
            // before/after stop and in the scalar tail.
            let mut wbuf = [b' '; 96];
            for b in 0u8..=255 {
                wbuf[pos] = b;
                let expected = scan_whitespace_scalar(&wbuf);
                let actual = scan_whitespace(&wbuf);
                assert_eq!(
                    actual, expected,
                    "whitespace mismatch pos={pos} b={b:#04x} mode={mode} backend={backend:?}"
                );
                wbuf[pos] = b' ';
            }
            // Newline (\n and \r) strictly before stop byte.
            if pos > 0 {
                for nl in [b'\n', b'\r'] {
                    wbuf.fill(b' ');
                    wbuf[pos - 1] = nl;
                    wbuf[pos] = b'X';
                    assert_eq!(
                        scan_whitespace(&wbuf),
                        (pos, true),
                        "nl before stop lost pos={pos} nl={nl:#04x} mode={mode} backend={backend:?}"
                    );
                }
            }
            // Newline strictly AFTER stop byte (same block, next block, and tail) must NOT leak.
            for nl in [b'\n', b'\r'] {
                wbuf.fill(b' ');
                wbuf[pos] = b'X';
                wbuf[pos + 1] = nl;
                if pos + 32 < 96 {
                    wbuf[pos + 32] = nl;
                }
                wbuf[95] = nl;
                assert_eq!(
                    scan_whitespace(&wbuf),
                    (pos, false),
                    "nl after stop leaked pos={pos} nl={nl:#04x} mode={mode} backend={backend:?}"
                );
            }
            // VT (0x0B) and FF (0x0C) and TAB (0x09) are whitespace without newline flag.
            wbuf.fill(b'\t');
            wbuf[pos] = 0x0b;
            if pos + 1 < 96 {
                wbuf[pos + 1] = 0x0c;
            }
            assert_eq!(scan_whitespace(&wbuf), (96, false));

            // 2. ASCII identifier scanner: all 256 bytes at `pos`.
            let mut ibuf = [b'a'; 96];
            for b in 0u8..=255 {
                ibuf[pos] = b;
                assert_eq!(
                    scan_ascii_ident(&ibuf),
                    scan_ascii_ident_scalar(&ibuf),
                    "ident mismatch pos={pos} b={b:#04x} mode={mode} backend={backend:?}"
                );
                ibuf[pos] = b'Z';
            }

            // 3. String scanner (single and double quotes): all 256 bytes at `pos`.
            let mut sbuf = [b'x'; 96];
            for quote in [b'\'', b'"'] {
                for b in 0u8..=255 {
                    sbuf[pos] = b;
                    assert_eq!(
                        scan_string_run(&sbuf, quote),
                        scan_string_run_scalar(&sbuf, quote),
                        "string mismatch quote={quote:#04x} pos={pos} b={b:#04x} mode={mode} backend={backend:?}"
                    );
                    sbuf[pos] = b'x';
                }
            }

            // 4. Single-line comment scanner: all 256 bytes at `pos`.
            let mut cbuf = [b'c'; 96];
            for b in 0u8..=255 {
                cbuf[pos] = b;
                assert_eq!(
                    scan_line_comment(&cbuf),
                    scan_line_comment_scalar(&cbuf),
                    "line_comment mismatch pos={pos} b={b:#04x} mode={mode} backend={backend:?}"
                );
                cbuf[pos] = b'c';
            }

            // 5. Template literal scanner: all 256 bytes at `pos`.
            let mut tbuf = [b't'; 96];
            for b in 0u8..=255 {
                tbuf[pos] = b;
                assert_eq!(
                    scan_template_run(&tbuf),
                    scan_template_run_scalar(&tbuf),
                    "template mismatch pos={pos} b={b:#04x} mode={mode} backend={backend:?}"
                );
                tbuf[pos] = b't';
            }

            // 6. Block comment scanner (A1): all 256 bytes at `pos`.
            let mut bcbuf = [b'b'; 96];
            for b in 0u8..=255 {
                bcbuf[pos] = b;
                assert_eq!(
                    scan_block_comment(&bcbuf),
                    scan_block_comment_scalar(&bcbuf),
                    "block_comment mismatch pos={pos} b={b:#04x} mode={mode} backend={backend:?}"
                );
                bcbuf[pos] = b'b';
            }
        }
    }

    #[test]
    fn all_five_scanners_cover_lengths_0_to_96_offsets_0_to_31_and_boundaries() {
        // Backing buffer with hostile stop bytes outside `[offset .. offset + len]`.
        let mut backing = [0u8; 32 + 96 + 32];

        // 1. Lengths 0..=96 x start offsets 0..=31 for no-stop and all-stop inputs.
        for offset in 0..=31usize {
            for len in 0..=96usize {
                // No stop bytes for ident/string/comment/template; stop bytes outside slice.
                backing.fill(b'\n');
                backing[offset..offset + len].fill(b'k');
                check_all_five(&backing[offset..offset + len], "all-k", None, offset);

                // All spaces (no stop byte for whitespace, immediate stop for ident).
                backing.fill(b'X');
                backing[offset..offset + len].fill(b' ');
                check_all_five(&backing[offset..offset + len], "all-space", None, offset);

                // All stop bytes for every scanner (`\r` stops string/comment/template/ident,
                // is newline whitespace for ws; `0x00` stops whitespace too).
                backing.fill(b'a');
                backing[offset..offset + len].fill(b'\r');
                check_all_five(&backing[offset..offset + len], "all-cr", None, offset);

                backing[offset..offset + len].fill(0x00);
                check_all_five(&backing[offset..offset + len], "all-nul", None, offset);
            }
        }

        // 2. Explicit boundary positions (15/16, 31/32, 63/64), multiple stop bytes,
        //    and tail-only stops/flags after the last full 32-byte block.
        let boundaries = [0usize, 1, 15, 16, 17, 31, 32, 33, 63, 64, 65, 94, 95];
        for offset in [0usize, 1, 7, 15, 16, 31] {
            for len in [0usize, 1, 15, 16, 17, 31, 32, 33, 47, 48, 63, 64, 65, 79, 95, 96] {
                for &stop1 in &boundaries {
                    if stop1 >= len {
                        continue;
                    }
                    // Single stop at boundary + tail flags for whitespace
                    backing.fill(b'!');
                    let slice = &mut backing[offset..offset + len];
                    slice.fill(b' ');
                    slice[stop1] = b'Z';
                    check_all_five(slice, "ws-single-stop", None, offset);

                    // Newline only in tail after full 32-byte blocks
                    slice.fill(b' ');
                    let tail_start = len & !31;
                    if tail_start < len {
                        slice[tail_start] = b'\n';
                        check_all_five(slice, "ws-tail-lf", None, offset);
                        slice[tail_start] = b'\r';
                        check_all_five(slice, "ws-tail-cr", None, offset);
                    }

                    // Multiple stop bytes across blocks for all non-ws scanners
                    for stop_byte in [b'*', b'"', b'\'', b'\\', b'\n', b'\r', 0xe2, b'`', b'$', b'!'] {
                        slice.fill(b'm');
                        slice[stop1] = stop_byte;
                        if stop1 + 1 < len {
                            slice[stop1 + 1] = b'\\';
                        }
                        if len > 0 {
                            slice[len - 1] = b'\r';
                        }
                        check_all_five(slice, "multi-stop", None, offset);
                    }
                }
            }
        }
    }

    #[test]
    fn all_five_scanners_seeded_random_differential() {
        const SEED: u64 = 0x5EED_CAFE_1234_5678;
        let mut rng = XorShift64::new(SEED);
        let mut backing = vec![0u8; 32 + 160 + 32];

        for case_idx in 0..2000usize {
            let offset = rng.next_usize(32);
            let len = rng.next_usize(161);
            // Fill guard regions with stop bytes.
            backing.fill(b'\n');
            let slice = &mut backing[offset..offset + len];

            match case_idx % 4 {
                0 => {
                    // Uniform arbitrary bytes 0..=255
                    for b in slice.iter_mut() {
                        *b = rng.next_u8();
                    }
                }
                1 => {
                    // Sparse stops over whitespace (mostly spaces/tabs/newlines so runs cross blocks)
                    for b in slice.iter_mut() {
                        let r = rng.next_u8();
                        *b = match r {
                            0..=180 => b' ',
                            181..=205 => b'\t',
                            206..=215 => 0x0b,
                            216..=225 => 0x0c,
                            226..=236 => b'\n',
                            237..=247 => b'\r',
                            _ => rng.next_u8(),
                        };
                    }
                }
                2 => {
                    // Sparse stops over ASCII identifier alphabet
                    for b in slice.iter_mut() {
                        let r = rng.next_u8();
                        *b = if r < 240 {
                            const ALPH: &[u8] =
                                b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_$";
                            ALPH[(r as usize) % ALPH.len()]
                        } else {
                            rng.next_u8()
                        };
                    }
                }
                _ => {
                    // Sparse stops over string/comment/template characters (including high UTF-8 bytes)
                    for b in slice.iter_mut() {
                        let r = rng.next_u8();
                        *b = if r < 236 {
                            let c = b'a' + (r % 26);
                            if r % 19 == 0 { 0xc3 } else { c }
                        } else {
                            const STOPS: &[u8] = &[b'*', b'"', b'\'', b'\\', b'\n', b'\r', 0xe2, b'`', b'$', 0];
                            STOPS[(r as usize) % STOPS.len()]
                        };
                    }
                }
            }

            let label = format!("rand-case-{case_idx}");
            check_all_five(&backing[offset..offset + len], &label, Some(SEED), offset);
        }
    }

    #[test]
    fn lexer_tokenize_utf8_across_simd_boundaries() {
        // Valid UTF-8 JS source exercising all 5 scanners across 16/32/64-byte boundaries,
        // including U+2028/U+2029 and U+20AC (€ = 0xE2 0x82 0xAC) inside line comments.
        let ws = " ".repeat(35) + "\t\x0b\x0c" + "\n" + &" ".repeat(34);
        let ident = format!("id_{}", "aZ09_$".repeat(12));
        let str_lit = format!("\"{}é€😀{}\"", "s".repeat(33), "t".repeat(34));
        let comment = format!("// {}€{}\n", "c".repeat(30), "d".repeat(35));
        let tpl = format!("`{}€${{1+2}}{}`", "p".repeat(33), "q".repeat(34));
        let src = format!("{ws}const {ident} = {str_lit};\n{comment}const t = {tpl};");

        let tokens = tokenize_js(&src).expect("valid UTF-8 JS must tokenize");
        assert!(tokens.iter().any(|t| matches!(&t.tok, JsTok::Ident(s) if s == &ident)));
        assert!(tokens.iter().any(|t| matches!(&t.tok, JsTok::Str(s) if s.to_string().contains("é€😀"))));
        assert!(tokens.iter().any(|t| matches!(&t.tok, JsTok::Template(_))));
        // First token `const` had a newline in the leading whitespace run.
        assert!(tokens[0].had_newline_before);
    }

    /// Reference pre-A1 byte-by-byte block comment skipper for differential checks.
    fn skip_block_comment_ref(bytes: &[u8], start: usize, mut had_nl: bool) -> Result<(usize, bool), &'static str> {
        let line_at = |pos: usize| {
            matches!(bytes[pos], b'\n' | b'\r')
                || matches!(bytes.get(pos..pos + 3), Some([0xe2, 0x80, 0xa8 | 0xa9]))
        };
        let mut i = start + 2;
        while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
            had_nl |= line_at(i);
            i += 1;
        }
        if i + 1 >= bytes.len() {
            return Err("SyntaxError: unterminated block comment");
        }
        Ok((i + 2, had_nl))
    }

    /// Runs the A1 block comment loop using `scan_block_comment` on raw bytes starting at `/*`.
    fn skip_block_comment_a1(bytes: &[u8], start: usize, mut had_nl: bool) -> Result<(usize, bool), &'static str> {
        let mut i = start + 2;
        loop {
            i += scan_block_comment(&bytes[i..]);
            if i + 1 >= bytes.len() {
                return Err("SyntaxError: unterminated block comment");
            }
            let cur = bytes[i];
            if cur == b'*' {
                if bytes[i + 1] == b'/' {
                    return Ok((i + 2, had_nl));
                }
                i += 1;
            } else if cur == b'\n' || cur == b'\r' {
                had_nl = true;
                i += 1;
            } else if matches!(bytes.get(i..i + 3), Some([0xe2, 0x80, 0xa8 | 0xa9])) {
                had_nl = true;
                i += 3;
            } else {
                i += 1;
            }
        }
    }

    #[test]
    fn a1_block_comments_match_reference_and_asi_across_boundaries() {
        // 1. Direct loop comparison against pre-A1 reference across tricky cases & boundaries.
        let cases: Vec<String> = vec![
            "/**/".into(),
            "/***/".into(),
            "/*/".into(),
            "/*".into(),
            "/*abc".into(),
            "/*abc*".into(),
            "/*abc\n".into(),
            "/*\r\n*/".into(),
            "/*\u{2028}*/".into(),
            "/*\u{2029}*/".into(),
            "/*€*/".into(),
            "/*€\u{2028}*/".into(),
            "/*\u{2028}".into(),
            "/* inline */ \n".into(),
            "/* a * b ** c ***/x\n".into(),
        ];
        for src in &cases {
            for init_nl in [false, true] {
                assert_eq!(
                    skip_block_comment_a1(src.as_bytes(), 0, init_nl),
                    skip_block_comment_ref(src.as_bytes(), 0, init_nl),
                    "block comment mismatch on {src:?} init_nl={init_nl}"
                );
            }
        }

        // Cross every 15/16/31/32/63/64 boundary with `*/`, `*x`, CRLF, U+2028/U+2029, and `€`.
        for pad in [0usize, 1, 14, 15, 16, 29, 30, 31, 32, 33, 62, 63, 64, 65, 95, 96] {
            let prefix = "a".repeat(pad);
            let variants = [
                format!("/*{prefix}*/\n"),
                format!("/*{prefix}**/*/\n"),
                format!("/*{prefix}*x*/\n"),
                format!("/*{prefix}\r\n{prefix}*/"),
                format!("/*{prefix}\u{2028}{prefix}*/"),
                format!("/*{prefix}\u{2029}{prefix}*/"),
                format!("/*{prefix}€{prefix}*/\n"),
                format!("/*{prefix}€{prefix}*"),
            ];
            for src in &variants {
                for init_nl in [false, true] {
                    assert_eq!(
                        skip_block_comment_a1(src.as_bytes(), 0, init_nl),
                        skip_block_comment_ref(src.as_bytes(), 0, init_nl),
                        "boundary mismatch pad={pad} init_nl={init_nl} src={src:?}"
                    );
                }
            }
        }

        // 2. Full `tokenize_js` verification: tokens, start/end, had_newline_before, errors.
        let check_toks = |src: &str, expect_second_nl: bool, expect_second_tok: JsTok| {
            let toks = tokenize_js(src).unwrap_or_else(|e| panic!("failed on {src:?}: {e}"));
            assert_eq!(toks[0].tok, JsTok::Ident("return".into()));
            assert_eq!(toks[0].start, 0);
            assert_eq!(toks[0].end, 6);
            assert_eq!(toks[1].tok, expect_second_tok, "src={src:?}");
            assert_eq!(
                toks[1].had_newline_before, expect_second_nl,
                "had_newline_before mismatch on {src:?}"
            );
            let expected_start = src.rfind('1').unwrap() as u32;
            assert_eq!(toks[1].start, expected_start, "start mismatch on {src:?}");
            assert_eq!(toks[1].end, expected_start + 1, "end mismatch on {src:?}");
        };

        check_toks("return/**/1", false, JsTok::Number(1.0));
        check_toks("return/***/1", false, JsTok::Number(1.0));
        check_toks("return/* inline € *** */1", false, JsTok::Number(1.0));
        check_toks(&format!("return/*{}€{}*/1", "x".repeat(31), "y".repeat(35)), false, JsTok::Number(1.0));
        check_toks("return/*\r\n*/1", true, JsTok::Number(1.0));
        check_toks(&format!("return/*{}\n{}*/1", "x".repeat(31), "y".repeat(35)), true, JsTok::Number(1.0));
        check_toks(&format!("return/*{}\u{2028}{}*/1", "x".repeat(31), "y".repeat(35)), true, JsTok::Number(1.0));
        check_toks(&format!("return/*{}\u{2029}{}*/1", "x".repeat(30), "y".repeat(35)), true, JsTok::Number(1.0));
        // Prior newline preserved through inline comment without newline:
        check_toks(&format!("return\n/*{}*/1", "x".repeat(40)), true, JsTok::Number(1.0));
        // Newline AFTER comment close still sets had_newline_before on next token, NOT before close:
        let after_nl = format!("return/*{}*/\n1", "x".repeat(40));
        check_toks(&after_nl, true, JsTok::Number(1.0));

        // Unterminated block comments must fail with exact SyntaxError.
        for bad in [
            "/*/",
            "/*",
            "/* unterminated *",
            &format!("/*{}*", "z".repeat(65)),
            &format!("/*{}\n{}", "z".repeat(33), "w".repeat(33)),
        ] {
            let err = tokenize_js(bad).expect_err(&format!("expected unterminated error on {bad:?}"));
            assert_eq!(err, "SyntaxError: unterminated block comment");
        }

        // 3. End-to-end JS ASI semantics: `return /* ... \n ... */ 1` returns undefined,
        //    whereas `return /* ... € ... */ 1` returns 1.
        let doc = ferrum_html::parse_html("<!DOCTYPE html><html><body></body></html>");
        let url = ferrum_net::Url::parse("https://ferrum.local/a1-asi").unwrap();
        let mut rt = crate::JsRuntime::new(doc, url, ferrum_net::HttpClient::new());
        let pad = "a".repeat(40);
        let script = format!(
            "function fInline() {{ return /*{pad}€{pad}***/ 1; }}\n\
             function fLf() {{ return /*{pad}\n{pad}*/ 1; }}\n\
             function fCrLf() {{ return /*{pad}\r\n{pad}*/ 1; }}\n\
             function fLs() {{ return /*{pad}\u{2028}{pad}*/ 1; }}\n\
             function fPs() {{ return /*{pad}\u{2029}{pad}*/ 1; }}\n\
             [fInline(), fLf(), fCrLf(), fLs(), fPs()].map(String).join(\"|\");"
        );
        let res = rt.eval_script(&script).expect("ASI block comment script");
        assert_eq!(rt.val_to_string(&res), "1|undefined|undefined|undefined|undefined");
    }

    /// Runs the A1 block comment loop using portable scalar `scan_block_comment_scalar`.
    fn skip_block_comment_scalar_loop(bytes: &[u8], start: usize, mut had_nl: bool) -> Result<(usize, bool), &'static str> {
        let mut i = start + 2;
        loop {
            i += scan_block_comment_scalar(&bytes[i..]);
            if i + 1 >= bytes.len() {
                return Err("SyntaxError: unterminated block comment");
            }
            let cur = bytes[i];
            if cur == b'*' {
                if bytes[i + 1] == b'/' {
                    return Ok((i + 2, had_nl));
                }
                i += 1;
            } else if cur == b'\n' || cur == b'\r' {
                had_nl = true;
                i += 1;
            } else if matches!(bytes.get(i..i + 3), Some([0xe2, 0x80, 0xa8 | 0xa9])) {
                had_nl = true;
                i += 3;
            } else {
                i += 1;
            }
        }
    }

    #[test]
    #[ignore = "§7.4 A1 block-comment AB/BA microbenchmark; run with --release -- --ignored --nocapture --test-threads=1"]
    fn bench_a1_block_comments() {
        use std::hint::black_box;
        use std::time::Instant;

        fn stats(mut xs: Vec<f64>) -> (f64, f64) {
            xs.sort_by(|a, b| a.total_cmp(b));
            let n = xs.len();
            let med = xs[n / 2];
            let iqr = xs[(3 * n) / 4] - xs[n / 4];
            (med, iqr)
        }

        const PAIRS: usize = 11;
        println!(
            "A1 block-comment benchmark (mode={}, backend={:?})",
            build_mode(),
            active_backend()
        );

        // 1. Direct scanner loop: old byte-by-byte vs portable scalar vs dispatched (AVX2 in default)
        for &(label, body_len) in &[
            ("empty_0B", 0usize),
            ("short_15B", 15),
            ("thresh_31B", 31),
            ("thresh_32B", 32),
            ("thresh_33B", 33),
            ("med_256B", 256),
            ("long_4096B", 4096),
            ("huge_65536B", 65536),
        ] {
            let src = format!("/*{}*/", "a".repeat(body_len));
            let bytes = src.as_bytes();
            // Verify equivalence before timing
            let expected = skip_block_comment_ref(bytes, 0, false);
            assert_eq!(skip_block_comment_scalar_loop(bytes, 0, false), expected);
            assert_eq!(skip_block_comment_a1(bytes, 0, false), expected);
            let iters = (400_000usize / (body_len.max(16) / 16)).clamp(200, 100_000);
            // Warmup
            for _ in 0..64 {
                black_box(skip_block_comment_ref(black_box(bytes), 0, false).unwrap());
                black_box(skip_block_comment_scalar_loop(black_box(bytes), 0, false).unwrap());
                black_box(skip_block_comment_a1(black_box(bytes), 0, false).unwrap());
            }
            let mut t_ref = Vec::with_capacity(PAIRS);
            let mut t_scl = Vec::with_capacity(PAIRS);
            let mut t_new = Vec::with_capacity(PAIRS);
            for p in 0..PAIRS {
                let run_ref = || {
                    let t0 = Instant::now();
                    let mut acc = 0usize;
                    for _ in 0..iters {
                        acc ^= skip_block_comment_ref(black_box(bytes), 0, false).unwrap().0;
                    }
                    black_box(acc);
                    t0.elapsed().as_nanos() as f64 / iters as f64
                };
                let run_scl = || {
                    let t0 = Instant::now();
                    let mut acc = 0usize;
                    for _ in 0..iters {
                        acc ^= skip_block_comment_scalar_loop(black_box(bytes), 0, false).unwrap().0;
                    }
                    black_box(acc);
                    t0.elapsed().as_nanos() as f64 / iters as f64
                };
                let run_new = || {
                    let t0 = Instant::now();
                    let mut acc = 0usize;
                    for _ in 0..iters {
                        acc ^= skip_block_comment_a1(black_box(bytes), 0, false).unwrap().0;
                    }
                    black_box(acc);
                    t0.elapsed().as_nanos() as f64 / iters as f64
                };
                if p % 2 == 0 {
                    t_ref.push(run_ref());
                    t_scl.push(run_scl());
                    t_new.push(run_new());
                } else {
                    t_new.push(run_new());
                    t_scl.push(run_scl());
                    t_ref.push(run_ref());
                }
            }
            let (m_ref, i_ref) = stats(t_ref);
            let (m_scl, i_scl) = stats(t_scl);
            let (m_new, i_new) = stats(t_new);
            println!(
                "  kernel {label:12}: old={m_ref:8.1}ns ({i_ref:5.1}) | scalar={m_scl:8.1}ns ({i_scl:5.1}) | disp={m_new:8.1}ns ({i_new:5.1}) | speedup={:.2}x",
                m_ref / m_new.max(0.01)
            );
        }

        // 2. Full `tokenize_js` workloads: absent, short, and long block comments
        let absent = "const x = a + b * 2; function f(n) { return n + 1; }\n".repeat(400);
        let short_comments = "/* a */ const x = /* b */ 1 + /* c */ 2;\n".repeat(400);
        let long_comments = format!("/* {} */\nconst x = 1;\n", "license header text ".repeat(120)).repeat(40);
        for (name, src) in [
            ("tokenize_no_comments", absent),
            ("tokenize_short_comments", short_comments),
            ("tokenize_long_comments", long_comments),
        ] {
            let expected = tokenize_js(&src).unwrap().len();
            let iters = 25usize;
            for _ in 0..5 {
                assert_eq!(tokenize_js(black_box(&src)).unwrap().len(), expected);
            }
            let mut times = Vec::with_capacity(PAIRS);
            for _ in 0..PAIRS {
                let t0 = Instant::now();
                let mut acc = 0usize;
                for _ in 0..iters {
                    acc += tokenize_js(black_box(&src)).unwrap().len();
                }
                black_box(acc);
                times.push(t0.elapsed().as_micros() as f64 / iters as f64);
            }
            let (med, iqr) = stats(times);
            println!("  js {name:24}: median={med:8.1}us (IQR {iqr:5.1}us, bytes={})", src.len());
        }
    }
}
