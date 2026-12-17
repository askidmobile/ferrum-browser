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
        js_kernels::select_scanner_backend(len, js_kernels::has_avx2())
    }

    fn check_all_five(
        slice: &[u8],
        ctx_label: &str,
        seed: Option<u64>,
        offset: usize,
    ) {
        let mode = build_mode();
        let expected_backend = expected_backend_for_len(slice.len());

        // 1. Whitespace scanner
        let ws_ref = scan_whitespace_scalar(slice);
        let ws_disp = scan_whitespace(slice);
        let (ws_direct, ws_backend) = match js_kernels::try_scan_whitespace_prefix(slice) {
            Some((n, nl)) => {
                let (t, tnl) = scan_whitespace_scalar(&slice[n..]);
                ((n + t, nl | tnl), KernelBackend::Avx2)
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
            Some(n) => (n + scan_ascii_ident_scalar(&slice[n..]), KernelBackend::Avx2),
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
                    KernelBackend::Avx2,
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
                KernelBackend::Avx2,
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
                KernelBackend::Avx2,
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
            assert_eq!(active_backend(), KernelBackend::Portable);
            assert_eq!(js_kernels::try_scan_whitespace_prefix(&ws96), None);
            assert_eq!(js_kernels::try_scan_ascii_ident_prefix(&id96), None);
            assert_eq!(js_kernels::try_scan_string_run_prefix(&id96, b'"'), None);
            assert_eq!(js_kernels::try_scan_line_comment_prefix(&id96), None);
            assert_eq!(js_kernels::try_scan_template_run_prefix(&id96), None);
        } else if js_kernels::has_avx2() {
            assert!(!js_kernels::is_portable_mode());
            assert_eq!(active_backend(), KernelBackend::Avx2);
            assert_eq!(js_kernels::try_scan_whitespace_prefix(&ws96), Some((96, false)));
            assert_eq!(js_kernels::try_scan_ascii_ident_prefix(&id96), Some(96));
            assert_eq!(js_kernels::try_scan_string_run_prefix(&id96, b'"'), Some(96));
            assert_eq!(js_kernels::try_scan_line_comment_prefix(&id96), Some(96));
            assert_eq!(js_kernels::try_scan_template_run_prefix(&id96), Some(96));
            // Short inputs (< 32) fall back to portable even with AVX2.
            assert_eq!(js_kernels::try_scan_whitespace_prefix(&ws96[..31]), None);
            assert_eq!(js_kernels::try_scan_ascii_ident_prefix(&id96[..31]), None);
            assert_eq!(js_kernels::try_scan_string_run_prefix(&id96[..31], b'"'), None);
            assert_eq!(js_kernels::try_scan_line_comment_prefix(&id96[..31]), None);
            assert_eq!(js_kernels::try_scan_template_run_prefix(&id96[..31]), None);
        } else {
            assert_eq!(active_backend(), KernelBackend::Portable);
            assert_eq!(js_kernels::try_scan_whitespace_prefix(&ws96), None);
            assert_eq!(js_kernels::try_scan_ascii_ident_prefix(&id96), None);
            assert_eq!(js_kernels::try_scan_string_run_prefix(&id96, b'"'), None);
            assert_eq!(js_kernels::try_scan_line_comment_prefix(&id96), None);
            assert_eq!(js_kernels::try_scan_template_run_prefix(&id96), None);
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
                    for stop_byte in [b'"', b'\'', b'\\', b'\n', b'\r', 0xe2, b'`', b'$', b'!'] {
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
                            const STOPS: &[u8] = &[b'"', b'\'', b'\\', b'\n', b'\r', 0xe2, b'`', b'$', 0];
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
}
