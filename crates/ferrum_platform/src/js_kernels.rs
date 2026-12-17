//! Platform-isolated CPU feature detection and hardware-accelerated byte
//! scanners used by the JavaScript engine (`ferrum_js`).
//!
//! All architecture-specific inline assembly, SIMD intrinsics, and runtime CPU
//! capability checks live strictly in this module so `ferrum_js` remains
//! platform-independent and safe. When the `portable-js-kernels` Cargo feature
//! is enabled (wired from `ferrum_js/portable-kernels`), every hardware path is
//! compiled out and all `try_scan_*` entry points return `None`.

#[cfg(all(target_arch = "x86_64", not(feature = "portable-js-kernels")))]
mod asm_x64;

/// Minimum remaining byte count required to engage 32-byte SIMD byte scanners.
pub const SCANNER_SIMD_MIN_LEN: usize = 32;

/// Execution backend selected for JS byte/JSON scanner kernels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KernelBackend {
    /// Portable scalar Rust fallback (non-SIMD target, CPU without required
    /// ISA extension, input shorter than SIMD threshold, or forced via
    /// `portable-js-kernels`).
    Portable,
    /// Hand-written x86-64 AVX2 scanner kernel.
    Avx2,
}

/// Returns `true` when `ferrum_platform` was compiled with `portable-js-kernels`.
#[inline]
pub const fn is_portable_mode() -> bool {
    cfg!(feature = "portable-js-kernels")
}

/// Cached AVX2 support probe: 0 = uninitialized, 1 = no AVX2, 2 = AVX2 available.
#[cfg(all(target_arch = "x86_64", not(feature = "portable-js-kernels")))]
static AVX2_STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Returns `true` when x86-64 AVX2 JS kernels are enabled at compile time
/// (`not(feature = "portable-js-kernels")`) and supported by the host CPU.
#[inline]
pub fn has_avx2() -> bool {
    #[cfg(all(target_arch = "x86_64", not(feature = "portable-js-kernels")))]
    {
        use std::sync::atomic::Ordering;
        match AVX2_STATE.load(Ordering::Relaxed) {
            2 => true,
            1 => false,
            _ => {
                let avail = std::arch::is_x86_feature_detected!("avx2");
                AVX2_STATE.store(if avail { 2 } else { 1 }, Ordering::Relaxed);
                avail
            }
        }
    }
    #[cfg(not(all(target_arch = "x86_64", not(feature = "portable-js-kernels"))))]
    {
        false
    }
}

/// Pure dispatch selector given an input byte length and a CPU AVX2 capability
/// flag. Exposed so tests can deterministically exercise both positive and
/// negative capability branches without ever forging hardware feature flags.
#[inline]
pub const fn select_scanner_backend(len: usize, avx2_available: bool) -> KernelBackend {
    if cfg!(all(
        target_arch = "x86_64",
        not(feature = "portable-js-kernels")
    )) && avx2_available
        && len >= SCANNER_SIMD_MIN_LEN
    {
        KernelBackend::Avx2
    } else {
        KernelBackend::Portable
    }
}

/// Returns the scanner backend currently selected for inputs of at least
/// [`SCANNER_SIMD_MIN_LEN`] bytes on this target, feature set, and host CPU.
#[inline]
pub fn active_scanner_backend() -> KernelBackend {
    select_scanner_backend(SCANNER_SIMD_MIN_LEN, has_avx2())
}

#[inline]
fn try_scan_whitespace_prefix_with_cap(
    bytes: &[u8],
    avx2_available: bool,
) -> Option<(usize, bool)> {
    #[cfg(all(target_arch = "x86_64", not(feature = "portable-js-kernels")))]
    if select_scanner_backend(bytes.len(), avx2_available) == KernelBackend::Avx2 {
        // SAFETY: `select_scanner_backend` returned `Avx2`, which guarantees
        // `avx2_available` is true and `bytes.len() >= SCANNER_SIMD_MIN_LEN`.
        // Callers of this private helper pass `has_avx2()` or `false`.
        return Some(unsafe { asm_x64::scan_whitespace_avx2_asm(bytes) });
    }
    #[cfg(not(all(target_arch = "x86_64", not(feature = "portable-js-kernels"))))]
    let _ = (bytes, avx2_available);
    None
}

#[inline]
fn try_scan_ascii_ident_prefix_with_cap(bytes: &[u8], avx2_available: bool) -> Option<usize> {
    #[cfg(all(target_arch = "x86_64", not(feature = "portable-js-kernels")))]
    if select_scanner_backend(bytes.len(), avx2_available) == KernelBackend::Avx2 {
        // SAFETY: `select_scanner_backend` verified `avx2_available` and length >= 32;
        // callers pass `has_avx2()` or `false`.
        return Some(unsafe { asm_x64::scan_ascii_ident_avx2_asm(bytes) });
    }
    #[cfg(not(all(target_arch = "x86_64", not(feature = "portable-js-kernels"))))]
    let _ = (bytes, avx2_available);
    None
}

#[inline]
fn try_scan_string_run_prefix_with_cap(
    bytes: &[u8],
    quote: u8,
    avx2_available: bool,
) -> Option<usize> {
    #[cfg(all(target_arch = "x86_64", not(feature = "portable-js-kernels")))]
    if select_scanner_backend(bytes.len(), avx2_available) == KernelBackend::Avx2 {
        // SAFETY: `select_scanner_backend` verified `avx2_available` and length >= 32;
        // callers pass `has_avx2()` or `false`.
        return Some(unsafe { asm_x64::scan_string_run_avx2_asm(bytes, quote) });
    }
    #[cfg(not(all(target_arch = "x86_64", not(feature = "portable-js-kernels"))))]
    let _ = (bytes, quote, avx2_available);
    None
}

#[inline]
fn try_scan_line_comment_prefix_with_cap(bytes: &[u8], avx2_available: bool) -> Option<usize> {
    #[cfg(all(target_arch = "x86_64", not(feature = "portable-js-kernels")))]
    if select_scanner_backend(bytes.len(), avx2_available) == KernelBackend::Avx2 {
        // SAFETY: `select_scanner_backend` verified `avx2_available` and length >= 32;
        // callers pass `has_avx2()` or `false`.
        return Some(unsafe { asm_x64::scan_line_comment_avx2_asm(bytes) });
    }
    #[cfg(not(all(target_arch = "x86_64", not(feature = "portable-js-kernels"))))]
    let _ = (bytes, avx2_available);
    None
}

#[inline]
fn try_scan_template_run_prefix_with_cap(bytes: &[u8], avx2_available: bool) -> Option<usize> {
    #[cfg(all(target_arch = "x86_64", not(feature = "portable-js-kernels")))]
    if select_scanner_backend(bytes.len(), avx2_available) == KernelBackend::Avx2 {
        // SAFETY: `select_scanner_backend` verified `avx2_available` and length >= 32;
        // callers pass `has_avx2()` or `false`.
        return Some(unsafe { asm_x64::scan_template_run_avx2_asm(bytes) });
    }
    #[cfg(not(all(target_arch = "x86_64", not(feature = "portable-js-kernels"))))]
    let _ = (bytes, avx2_available);
    None
}

#[inline]
fn try_scan_block_comment_prefix_with_cap(bytes: &[u8], avx2_available: bool) -> Option<usize> {
    #[cfg(all(target_arch = "x86_64", not(feature = "portable-js-kernels")))]
    if select_scanner_backend(bytes.len(), avx2_available) == KernelBackend::Avx2 {
        // SAFETY: `select_scanner_backend` verified `avx2_available` and length >= 32;
        // callers pass `has_avx2()` or `false`.
        return Some(unsafe { asm_x64::scan_block_comment_avx2_asm(bytes) });
    }
    #[cfg(not(all(target_arch = "x86_64", not(feature = "portable-js-kernels"))))]
    let _ = (bytes, avx2_available);
    None
}

#[inline]
fn try_scan_json_ws_prefix_with_cap(bytes: &[u8], avx2_available: bool) -> Option<usize> {
    #[cfg(all(target_arch = "x86_64", not(feature = "portable-js-kernels")))]
    if select_scanner_backend(bytes.len(), avx2_available) == KernelBackend::Avx2 {
        // SAFETY: `select_scanner_backend` verified `avx2_available` and length >= 32;
        // callers pass `has_avx2()` or `false`.
        return Some(unsafe { asm_x64::scan_json_ws_avx2_asm(bytes) });
    }
    #[cfg(not(all(target_arch = "x86_64", not(feature = "portable-js-kernels"))))]
    let _ = (bytes, avx2_available);
    None
}

#[inline]
fn try_scan_json_string_with_cap(
    bytes: &[u8],
    start: usize,
    avx2_available: bool,
) -> Option<usize> {
    let remaining = bytes.len().saturating_sub(start);
    #[cfg(all(target_arch = "x86_64", not(feature = "portable-js-kernels")))]
    if select_scanner_backend(remaining, avx2_available) == KernelBackend::Avx2 {
        // SAFETY: `select_scanner_backend` verified `avx2_available` and
        // `remaining >= 32` (so `start < bytes.len()`); callers pass `has_avx2()` or `false`.
        return Some(unsafe { asm_x64::scan_json_string_avx2(bytes, start) });
    }
    #[cfg(not(all(target_arch = "x86_64", not(feature = "portable-js-kernels"))))]
    let _ = (bytes, remaining, avx2_available);
    None
}

/// Hardware-accelerated prefix scanner for ASCII whitespace (`0x09..=0x0D` or `0x20`),
/// tracking whether `\n` (`0x0A`) or `\r` (`0x0D`) occurred strictly before the
/// first non-whitespace byte.
///
/// **Prefix contract:** Returns `Some((consumed, saw_nl))` when the hardware kernel
/// executed (`consumed <= bytes.len()`). The hardware kernel only inspects whole
/// 32-byte blocks (`bytes[..bytes.len() & !31]`); the caller **must** finish
/// `&bytes[consumed..]` with its portable scalar fallback and combine `saw_nl | tail_nl`.
/// Returns `None` when hardware acceleration is disabled, unsupported, or
/// `bytes.len() < SCANNER_SIMD_MIN_LEN`.
#[inline]
pub fn try_scan_whitespace_prefix(bytes: &[u8]) -> Option<(usize, bool)> {
    if bytes.len() < SCANNER_SIMD_MIN_LEN {
        return None;
    }
    try_scan_whitespace_prefix_with_cap(bytes, has_avx2())
}

/// Hardware-accelerated prefix scanner for ASCII identifier continuation bytes
/// (`[A-Za-z0-9_$]`).
///
/// **Prefix contract:** Returns `Some(consumed)` (`consumed <= bytes.len()`) when
/// the hardware kernel executed on whole 32-byte blocks; the caller **must** finish
/// `&bytes[consumed..]` with its portable scalar fallback. Returns `None` when
/// hardware acceleration is not selected.
#[inline]
pub fn try_scan_ascii_ident_prefix(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < SCANNER_SIMD_MIN_LEN {
        return None;
    }
    try_scan_ascii_ident_prefix_with_cap(bytes, has_avx2())
}

/// Hardware-accelerated prefix scanner for JS string-literal runs stopping at
/// `quote`, `'\\'`, `'\n'`, or `'\r'`.
///
/// **Prefix contract:** Returns `Some(consumed)` (`consumed <= bytes.len()`) when
/// the hardware kernel executed on whole 32-byte blocks; the caller **must** finish
/// `&bytes[consumed..]` with its portable scalar fallback. Returns `None` when
/// hardware acceleration is not selected.
#[inline]
pub fn try_scan_string_run_prefix(bytes: &[u8], quote: u8) -> Option<usize> {
    if bytes.len() < SCANNER_SIMD_MIN_LEN {
        return None;
    }
    try_scan_string_run_prefix_with_cap(bytes, quote, has_avx2())
}

/// Hardware-accelerated prefix scanner for single-line JS comments stopping at
/// `\n`, `\r`, or `0xE2` (UTF-8 lead byte of U+2028/U+2029).
///
/// **Prefix contract:** Returns `Some(consumed)` (`consumed <= bytes.len()`) when
/// the hardware kernel executed on whole 32-byte blocks; the caller **must** finish
/// `&bytes[consumed..]` with its portable scalar fallback. Returns `None` when
/// hardware acceleration is not selected.
#[inline]
pub fn try_scan_line_comment_prefix(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < SCANNER_SIMD_MIN_LEN {
        return None;
    }
    try_scan_line_comment_prefix_with_cap(bytes, has_avx2())
}

/// Hardware-accelerated prefix scanner for JS template literal text stopping at
/// `` ` ``, `'\\'`, `'$'`, or `'\r'`.
///
/// **Prefix contract:** Returns `Some(consumed)` (`consumed <= bytes.len()`) when
/// the hardware kernel executed on whole 32-byte blocks; the caller **must** finish
/// `&bytes[consumed..]` with its portable scalar fallback. Returns `None` when
/// hardware acceleration is not selected.
#[inline]
pub fn try_scan_template_run_prefix(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < SCANNER_SIMD_MIN_LEN {
        return None;
    }
    try_scan_template_run_prefix_with_cap(bytes, has_avx2())
}

/// Hardware-accelerated prefix scanner for JS block comments (`/* ... */`)
/// stopping at `'*'`, `'\n'`, `'\r'`, or `0xE2` (UTF-8 lead byte of U+2028/U+2029).
///
/// **Prefix contract:** Returns `Some(consumed)` (`consumed <= bytes.len()`) when
/// the hardware kernel executed on whole 32-byte blocks; the caller **must** finish
/// `&bytes[consumed..]` with its portable scalar fallback and check `*/` and
/// U+2028/U+2029 across block boundaries. Returns `None` when hardware acceleration
/// is not selected.
#[inline]
pub fn try_scan_block_comment_prefix(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < SCANNER_SIMD_MIN_LEN {
        return None;
    }
    try_scan_block_comment_prefix_with_cap(bytes, has_avx2())
}

/// Hardware-accelerated prefix scanner for strict JSON whitespace: skips ONLY
/// `0x20` (`' '`), `0x09` (`'\t'`), `0x0A` (`'\n'`), and `0x0D` (`'\r'`).
/// Never treats JS VT (`0x0B`) or FF (`0x0C`) as whitespace.
///
/// **Prefix contract:** Returns `Some(consumed)` (`consumed <= bytes.len()`) when
/// the hardware kernel executed on whole 32-byte blocks; the caller **must** finish
/// `&bytes[consumed..]` with its portable scalar fallback. Returns `None` when
/// hardware acceleration is not selected.
#[inline]
pub fn try_scan_json_ws_prefix(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < SCANNER_SIMD_MIN_LEN {
        return None;
    }
    try_scan_json_ws_prefix_with_cap(bytes, has_avx2())
}

/// Hardware-accelerated full scanner for JSON strings: scans `bytes[start..]`
/// until the first `"`, `\`, or ASCII control byte (`< 0x20`).
///
/// **Full-result contract:** Unlike the prefix-only lexer scanners, when this
/// function returns `Some(abs_index)` it has already scanned both the 32-byte
/// vector blocks and the remaining scalar tail, returning the final absolute
/// byte offset in `start..=bytes.len()`. Returns `None` when hardware
/// acceleration is disabled, unsupported, `start > bytes.len()`, or
/// `bytes.len() - start < SCANNER_SIMD_MIN_LEN`.
#[inline]
pub fn try_scan_json_string(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.len().saturating_sub(start) < SCANNER_SIMD_MIN_LEN {
        return None;
    }
    try_scan_json_string_with_cap(bytes, start, has_avx2())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ref_whitespace(bytes: &[u8]) -> (usize, bool) {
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

    fn ref_ident(bytes: &[u8]) -> usize {
        bytes
            .iter()
            .take_while(|&&b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
            .count()
    }

    fn ref_string(bytes: &[u8], quote: u8) -> usize {
        bytes
            .iter()
            .take_while(|&&b| b != quote && b != b'\\' && b != b'\n' && b != b'\r')
            .count()
    }

    fn ref_line_comment(bytes: &[u8]) -> usize {
        bytes
            .iter()
            .take_while(|&&b| b != b'\n' && b != b'\r' && b != 0xe2)
            .count()
    }

    fn ref_template(bytes: &[u8]) -> usize {
        bytes
            .iter()
            .take_while(|&&b| b != b'`' && b != b'\\' && b != b'$' && b != b'\r')
            .count()
    }

    fn ref_block_comment(bytes: &[u8]) -> usize {
        bytes
            .iter()
            .take_while(|&&b| b != b'*' && b != b'\n' && b != b'\r' && b != 0xe2)
            .count()
    }

    fn ref_json_ws(bytes: &[u8]) -> usize {
        bytes
            .iter()
            .take_while(|&&b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
            .count()
    }

    fn ref_json_string(bytes: &[u8], start: usize) -> usize {
        let mut i = start;
        while let Some(&b) = bytes.get(i) {
            if b == b'"' || b == b'\\' || b < 32 {
                break;
            }
            i += 1;
        }
        i
    }

    #[test]
    fn dispatch_selection_covers_portable_short_and_negative_avx2_branches() {
        assert_eq!(is_portable_mode(), cfg!(feature = "portable-js-kernels"));

        let buf96 = [b'a'; 96];
        let ws96 = [b' '; 96];

        // Negative capability branch (without forging AVX2=true): must ALWAYS choose Portable.
        for len in [0usize, 1, 15, 16, 31, 32, 33, 63, 64, 96] {
            assert_eq!(
                select_scanner_backend(len, false),
                KernelBackend::Portable,
                "avx2_available=false must always select Portable (len={len})"
            );
        }
        assert_eq!(try_scan_whitespace_prefix_with_cap(&ws96, false), None);
        assert_eq!(try_scan_ascii_ident_prefix_with_cap(&buf96, false), None);
        assert_eq!(
            try_scan_string_run_prefix_with_cap(&buf96, b'"', false),
            None
        );
        assert_eq!(try_scan_line_comment_prefix_with_cap(&buf96, false), None);
        assert_eq!(try_scan_template_run_prefix_with_cap(&buf96, false), None);
        assert_eq!(try_scan_block_comment_prefix_with_cap(&buf96, false), None);
        assert_eq!(try_scan_json_ws_prefix_with_cap(&ws96, false), None);
        assert_eq!(try_scan_json_string_with_cap(&buf96, 0, false), None);

        // Short inputs (< 32 bytes) must always select Portable even on AVX2 hosts.
        for len in 0..SCANNER_SIMD_MIN_LEN {
            assert_eq!(
                select_scanner_backend(len, has_avx2()),
                KernelBackend::Portable,
                "len={len} < 32 must select Portable"
            );
            assert_eq!(try_scan_whitespace_prefix(&ws96[..len]), None);
            assert_eq!(try_scan_ascii_ident_prefix(&buf96[..len]), None);
            assert_eq!(try_scan_string_run_prefix(&buf96[..len], b'"'), None);
            assert_eq!(try_scan_line_comment_prefix(&buf96[..len]), None);
            assert_eq!(try_scan_template_run_prefix(&buf96[..len]), None);
            assert_eq!(try_scan_block_comment_prefix(&buf96[..len]), None);
            assert_eq!(try_scan_json_ws_prefix(&ws96[..len]), None);
            assert_eq!(try_scan_json_string(&buf96[..len], 0), None);
        }
        // JSON with start == len or start > len or remaining < 32 must return None.
        assert_eq!(try_scan_json_string(&buf96, 96), None);
        assert_eq!(try_scan_json_string(&buf96, 97), None);
        assert_eq!(try_scan_json_string(&buf96, 65), None);

        if cfg!(feature = "portable-js-kernels") {
            assert!(!has_avx2());
            assert_eq!(active_scanner_backend(), KernelBackend::Portable);
            assert_eq!(select_scanner_backend(96, true), KernelBackend::Portable);
            assert_eq!(try_scan_whitespace_prefix(&ws96), None);
            assert_eq!(try_scan_ascii_ident_prefix(&buf96), None);
            assert_eq!(try_scan_string_run_prefix(&buf96, b'"'), None);
            assert_eq!(try_scan_line_comment_prefix(&buf96), None);
            assert_eq!(try_scan_template_run_prefix(&buf96), None);
            assert_eq!(try_scan_block_comment_prefix(&buf96), None);
            assert_eq!(try_scan_json_ws_prefix(&ws96), None);
            assert_eq!(try_scan_json_string(&buf96, 0), None);
        } else if has_avx2() {
            assert_eq!(active_scanner_backend(), KernelBackend::Avx2);
            assert_eq!(select_scanner_backend(32, true), KernelBackend::Avx2);
            assert_eq!(try_scan_whitespace_prefix(&ws96), Some((96, false)));
            assert_eq!(try_scan_ascii_ident_prefix(&buf96), Some(96));
            assert_eq!(try_scan_string_run_prefix(&buf96, b'"'), Some(96));
            assert_eq!(try_scan_line_comment_prefix(&buf96), Some(96));
            assert_eq!(try_scan_template_run_prefix(&buf96), Some(96));
            assert_eq!(try_scan_block_comment_prefix(&buf96), Some(96));
            assert_eq!(try_scan_json_ws_prefix(&ws96), Some(96));
            assert_eq!(try_scan_json_string(&buf96, 0), Some(96));
            assert_eq!(try_scan_json_string(&buf96, 64), Some(96));
        } else {
            assert_eq!(active_scanner_backend(), KernelBackend::Portable);
        }
    }

    #[test]
    fn public_try_scanners_match_reference_across_all_targets_and_modes() {
        // Runs unconditionally on every target (x86_64, aarch64, ...) and feature mode
        // (default and portable-js-kernels), verifying safe entry points and reference
        // equivalence on lengths 0..=96, offsets 0..=31, and seeded pseudo-random inputs.
        let mut seed = 0xD1B5_4A32_D192_ED03u64;
        let mut next_u64 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        let mut backing = vec![0u8; 32 + 128 + 32];
        for case_idx in 0..512usize {
            let offset = (next_u64() as usize) % 32;
            let len = if case_idx <= 96 {
                case_idx
            } else {
                (next_u64() as usize) % 129
            };
            backing.fill(b'\n');
            let slice = &mut backing[offset..offset + len];
            for b in slice.iter_mut() {
                let r = (next_u64() >> 56) as u8;
                *b = match case_idx % 4 {
                    0 => r,
                    1 if r < 220 => b' ',
                    1 if r < 235 => b'\n',
                    2 if r < 235 => b'a' + (r % 26),
                    _ if r < 235 => 0x80 | r,
                    _ => r,
                };
            }
            let slice = &backing[offset..offset + len];
            let expected_backend = select_scanner_backend(slice.len(), has_avx2());

            let (ws_res, ws_be) = match try_scan_whitespace_prefix(slice) {
                Some((n, nl)) => {
                    let (t, tnl) = ref_whitespace(&slice[n..]);
                    ((n + t, nl | tnl), KernelBackend::Avx2)
                }
                None => (ref_whitespace(slice), KernelBackend::Portable),
            };
            assert_eq!(ws_be, expected_backend, "ws backend case={case_idx}");
            assert_eq!(ws_res, ref_whitespace(slice), "ws result case={case_idx}");

            let (id_res, id_be) = match try_scan_ascii_ident_prefix(slice) {
                Some(n) => (n + ref_ident(&slice[n..]), KernelBackend::Avx2),
                None => (ref_ident(slice), KernelBackend::Portable),
            };
            assert_eq!(id_be, expected_backend, "ident backend case={case_idx}");
            assert_eq!(id_res, ref_ident(slice), "ident result case={case_idx}");

            for quote in [b'\'', b'"'] {
                let (s_res, s_be) = match try_scan_string_run_prefix(slice, quote) {
                    Some(n) => (n + ref_string(&slice[n..], quote), KernelBackend::Avx2),
                    None => (ref_string(slice, quote), KernelBackend::Portable),
                };
                assert_eq!(s_be, expected_backend, "string backend case={case_idx}");
                assert_eq!(
                    s_res,
                    ref_string(slice, quote),
                    "string result case={case_idx}"
                );
            }

            let (c_res, c_be) = match try_scan_line_comment_prefix(slice) {
                Some(n) => (n + ref_line_comment(&slice[n..]), KernelBackend::Avx2),
                None => (ref_line_comment(slice), KernelBackend::Portable),
            };
            assert_eq!(c_be, expected_backend, "comment backend case={case_idx}");
            assert_eq!(c_res, ref_line_comment(slice), "comment result case={case_idx}");

            let (t_res, t_be) = match try_scan_template_run_prefix(slice) {
                Some(n) => (n + ref_template(&slice[n..]), KernelBackend::Avx2),
                None => (ref_template(slice), KernelBackend::Portable),
            };
            assert_eq!(t_be, expected_backend, "template backend case={case_idx}");
            assert_eq!(t_res, ref_template(slice), "template result case={case_idx}");

            let (bc_res, bc_be) = match try_scan_block_comment_prefix(slice) {
                Some(n) => (n + ref_block_comment(&slice[n..]), KernelBackend::Avx2),
                None => (ref_block_comment(slice), KernelBackend::Portable),
            };
            assert_eq!(bc_be, expected_backend, "block_comment backend case={case_idx}");
            assert_eq!(
                bc_res,
                ref_block_comment(slice),
                "block_comment result case={case_idx}"
            );

            let (jw_res, jw_be) = match try_scan_json_ws_prefix(slice) {
                Some(n) => (n + ref_json_ws(&slice[n..]), KernelBackend::Avx2),
                None => (ref_json_ws(slice), KernelBackend::Portable),
            };
            assert_eq!(jw_be, expected_backend, "json_ws backend case={case_idx}");
            assert_eq!(jw_res, ref_json_ws(slice), "json_ws result case={case_idx}");

            let start = if slice.is_empty() {
                0
            } else {
                (next_u64() as usize) % (slice.len() + 2)
            };
            let j_expected_be =
                select_scanner_backend(slice.len().saturating_sub(start), has_avx2());
            let (j_res, j_be) = match try_scan_json_string(slice, start) {
                Some(pos) => (pos, KernelBackend::Avx2),
                None => (ref_json_string(slice, start), KernelBackend::Portable),
            };
            assert_eq!(j_be, j_expected_be, "json backend case={case_idx}");
            assert_eq!(
                j_res,
                ref_json_string(slice, start),
                "json result case={case_idx}"
            );
        }
    }

    #[cfg(all(target_arch = "x86_64", not(feature = "portable-js-kernels")))]
    #[test]
    fn direct_avx2_kernels_verify_prefix_and_full_contracts() {
        if !has_avx2() {
            return;
        }

        // 1. Direct kernel invocation across lengths 0..=96 (including < 32!).
        for len in 0..=96usize {
            let block_end = len & !31;

            let ws = vec![b' '; len];
            // SAFETY: `has_avx2()` checked above.
            let (n, nl) = unsafe { asm_x64::scan_whitespace_avx2_asm(&ws) };
            assert_eq!((n, nl), (block_end, false), "ws all-spaces len={len}");

            let ident = vec![b'a'; len];
            // SAFETY: `has_avx2()` checked above.
            assert_eq!(
                unsafe { asm_x64::scan_ascii_ident_avx2_asm(&ident) },
                block_end,
                "ident all-valid len={len}"
            );
            // SAFETY: `has_avx2()` checked above.
            assert_eq!(
                unsafe { asm_x64::scan_string_run_avx2_asm(&ident, b'"') },
                block_end,
                "string all-valid len={len}"
            );
            // SAFETY: `has_avx2()` checked above.
            assert_eq!(
                unsafe { asm_x64::scan_line_comment_avx2_asm(&ident) },
                block_end,
                "comment all-valid len={len}"
            );
            // SAFETY: `has_avx2()` checked above.
            assert_eq!(
                unsafe { asm_x64::scan_template_run_avx2_asm(&ident) },
                block_end,
                "template all-valid len={len}"
            );
            // SAFETY: `has_avx2()` checked above.
            assert_eq!(
                unsafe { asm_x64::scan_block_comment_avx2_asm(&ident) },
                block_end,
                "block_comment all-valid len={len}"
            );
            // SAFETY: `has_avx2()` checked above.
            assert_eq!(
                unsafe { asm_x64::scan_json_ws_avx2_asm(&ws) },
                block_end,
                "json_ws all-spaces len={len}"
            );

            // JSON direct kernel includes scalar tail for every start in 0..=len+1.
            for start in [0usize, 1, 15, 16, 31, 32, len.saturating_sub(1), len, len + 1] {
                if start > len + 1 {
                    continue;
                }
                // SAFETY: `has_avx2()` checked above.
                let actual = unsafe { asm_x64::scan_json_string_avx2(&ident, start) };
                assert_eq!(
                    actual,
                    ref_json_string(&ident, start),
                    "json direct len={len} start={start}"
                );
            }
        }

        // 2. All 256 byte values at every position 0..=64 in a 96-byte buffer.
        for pos in 0..=64usize {
            let mut ws = [b' '; 96];
            let mut buf = [b'a'; 96];
            for b in 0u8..=255 {
                ws[pos] = b;
                // SAFETY: `has_avx2()` checked above.
                let (pn, pnl) = unsafe { asm_x64::scan_whitespace_avx2_asm(&ws) };
                let (tn, tnl) = ref_whitespace(&ws[pn..]);
                assert_eq!(
                    (pn + tn, pnl | tnl),
                    ref_whitespace(&ws),
                    "direct ws pos={pos} b={b:#04x}"
                );
                // SAFETY: `has_avx2()` checked above.
                let jw_p = unsafe { asm_x64::scan_json_ws_avx2_asm(&ws) };
                assert_eq!(
                    jw_p + ref_json_ws(&ws[jw_p..]),
                    ref_json_ws(&ws),
                    "direct json_ws pos={pos} b={b:#04x}"
                );
                ws[pos] = b' ';

                buf[pos] = b;
                // SAFETY: `has_avx2()` checked above.
                let id_p = unsafe { asm_x64::scan_ascii_ident_avx2_asm(&buf) };
                assert_eq!(
                    id_p + ref_ident(&buf[id_p..]),
                    ref_ident(&buf),
                    "direct ident pos={pos} b={b:#04x}"
                );
                for quote in [b'\'', b'"'] {
                    // SAFETY: `has_avx2()` checked above.
                    let s_p = unsafe { asm_x64::scan_string_run_avx2_asm(&buf, quote) };
                    assert_eq!(
                        s_p + ref_string(&buf[s_p..], quote),
                        ref_string(&buf, quote),
                        "direct string quote={quote:#04x} pos={pos} b={b:#04x}"
                    );
                }
                // SAFETY: `has_avx2()` checked above.
                let c_p = unsafe { asm_x64::scan_line_comment_avx2_asm(&buf) };
                assert_eq!(
                    c_p + ref_line_comment(&buf[c_p..]),
                    ref_line_comment(&buf),
                    "direct comment pos={pos} b={b:#04x}"
                );
                // SAFETY: `has_avx2()` checked above.
                let t_p = unsafe { asm_x64::scan_template_run_avx2_asm(&buf) };
                assert_eq!(
                    t_p + ref_template(&buf[t_p..]),
                    ref_template(&buf),
                    "direct template pos={pos} b={b:#04x}"
                );
                // SAFETY: `has_avx2()` checked above.
                let bc_p = unsafe { asm_x64::scan_block_comment_avx2_asm(&buf) };
                assert_eq!(
                    bc_p + ref_block_comment(&buf[bc_p..]),
                    ref_block_comment(&buf),
                    "direct block_comment pos={pos} b={b:#04x}"
                );
                // SAFETY: `has_avx2()` checked above.
                let j_a = unsafe { asm_x64::scan_json_string_avx2(&buf, 0) };
                assert_eq!(
                    j_a,
                    ref_json_string(&buf, 0),
                    "direct json pos={pos} b={b:#04x}"
                );
                buf[pos] = b'a';
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn hardware_scanners_never_overread_past_guard_page_boundaries() {
        use core::ffi::c_void;
        use core::ptr::null_mut;

        const MEM_COMMIT: u32 = 0x1000;
        const MEM_RESERVE: u32 = 0x2000;
        const MEM_RELEASE: u32 = 0x8000;
        const PAGE_NOACCESS: u32 = 0x01;
        const PAGE_READWRITE: u32 = 0x04;

        #[repr(C)]
        struct SystemInfo {
            arch_or_oem: u32,
            page_size: u32,
            min_addr: *mut c_void,
            max_addr: *mut c_void,
            active_proc_mask: usize,
            num_processors: u32,
            proc_type: u32,
            alloc_granularity: u32,
            proc_level: u16,
            proc_rev: u16,
        }

        unsafe extern "system" {
            fn GetSystemInfo(info: *mut SystemInfo);
            fn VirtualAlloc(addr: *mut c_void, size: usize, alloc_type: u32, protect: u32) -> *mut c_void;
            fn VirtualProtect(addr: *mut c_void, size: usize, new_protect: u32, old_protect: *mut u32) -> i32;
            fn VirtualFree(addr: *mut c_void, size: usize, free_type: u32) -> i32;
        }

        struct GuardedPage {
            base: *mut u8,
            rw: *mut u8,
            page_size: usize,
        }

        impl GuardedPage {
            fn new() -> Self {
                let mut info = SystemInfo {
                    arch_or_oem: 0,
                    page_size: 0,
                    min_addr: null_mut(),
                    max_addr: null_mut(),
                    active_proc_mask: 0,
                    num_processors: 0,
                    proc_type: 0,
                    alloc_granularity: 0,
                    proc_level: 0,
                    proc_rev: 0,
                };
                // SAFETY: `info` is a valid writable `SystemInfo`.
                unsafe { GetSystemInfo(&mut info) };
                let page_size = (info.page_size as usize).max(4096);
                let total = page_size * 3;
                // SAFETY: Allocate 3 contiguous pages: [NOACCESS][READWRITE][NOACCESS].
                let base = unsafe {
                    VirtualAlloc(null_mut(), total, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
                } as *mut u8;
                assert!(!base.is_null(), "VirtualAlloc failed");
                let mut old = 0u32;
                // SAFETY: Protect first and third pages with PAGE_NOACCESS.
                let ok1 = unsafe { VirtualProtect(base as *mut c_void, page_size, PAGE_NOACCESS, &mut old) };
                let ok2 = unsafe {
                    VirtualProtect(
                        base.add(page_size * 2) as *mut c_void,
                        page_size,
                        PAGE_NOACCESS,
                        &mut old,
                    )
                };
                assert!(ok1 != 0 && ok2 != 0, "VirtualProtect failed");
                Self {
                    base,
                    rw: unsafe { base.add(page_size) },
                    page_size,
                }
            }
        }

        impl Drop for GuardedPage {
            fn drop(&mut self) {
                // SAFETY: `self.base` was allocated by `VirtualAlloc`.
                unsafe {
                    let _ = VirtualFree(self.base as *mut c_void, 0, MEM_RELEASE);
                }
            }
        }

        let gp = GuardedPage::new();
        // Exercise both ends of the readable page for every length 0..=96:
        // flush against the leading PAGE_NOACCESS and flush against the trailing PAGE_NOACCESS.
        for len in 0..=96usize {
            let offsets = [0usize, gp.page_size - len];
            for off in offsets {
                // SAFETY: `[gp.rw + off .. gp.rw + off + len]` stays inside the middle RW page.
                let slice = unsafe { core::slice::from_raw_parts_mut(gp.rw.add(off), len) };

                // All spaces (no stop byte -> must read to exact end without over-reading).
                slice.fill(b' ');
                if let Some((n, nl)) = try_scan_whitespace_prefix(slice) {
                    let (t, tnl) = ref_whitespace(&slice[n..]);
                    assert_eq!((n + t, nl | tnl), (len, false));
                }
                if let Some(n) = try_scan_json_ws_prefix(slice) {
                    assert_eq!(n + ref_json_ws(&slice[n..]), len);
                }

                // All ident/non-stop bytes (no stop byte -> must scan full length safely).
                slice.fill(b'a');
                if let Some(n) = try_scan_ascii_ident_prefix(slice) {
                    assert_eq!(n + ref_ident(&slice[n..]), len);
                }
                if let Some(n) = try_scan_string_run_prefix(slice, b'"') {
                    assert_eq!(n + ref_string(&slice[n..], b'"'), len);
                }
                if let Some(n) = try_scan_line_comment_prefix(slice) {
                    assert_eq!(n + ref_line_comment(&slice[n..]), len);
                }
                if let Some(n) = try_scan_template_run_prefix(slice) {
                    assert_eq!(n + ref_template(&slice[n..]), len);
                }
                if let Some(n) = try_scan_block_comment_prefix(slice) {
                    assert_eq!(n + ref_block_comment(&slice[n..]), len);
                }
                for start in [0usize, 1, 15, 16, 31, len] {
                    if start <= len
                        && let Some(pos) = try_scan_json_string(slice, start)
                    {
                        assert_eq!(pos, len);
                    }
                }
            }
        }
    }
}
